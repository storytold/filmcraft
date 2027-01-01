//! Effect Controls for a selected transition and its Set Transition Duration form.
//!
//! The settings edit the duration, alignment, direction, Start/End progress range and effect
//! parameters. Above them the A/B previews show the outgoing (A-roll) and incoming (B-roll) cards,
//! or their own clip frames when **Show Actual Sources** is on, and the Start / End sliders limit
//! which part of the transition renders (Start/End percentages; hold Shift while moving one to
//! move both together). A video transition also shows an animated picture of the sequence across
//! the transition with a **Play the Transition** button (it plays the transition's timeline span
//! without moving the playhead; audio transitions have no audible preview). The adjacent timeline
//! shows the outgoing clip, transition, incoming clip, cut and ruler; its span edits change the
//! transition, while a cut drag rolls the clips together on release. A right-click on a transition
//! in the Timeline opens the same settings in a popup.
//!
//! Automation keys begin with `effectControls.transition`: `duration`, `alignment` and its
//! `option.<id>` parts, `reverse`, `start`, `end`, `showSources`, `ab.a`, `ab.b`, `preview`,
//! `play`, `previewPosition`, `reset`, `param.<id>`, and `timeline` with its `ruler`, `a`, `b`,
//! `span`, `span.in`, `span.out`, `cut`, `cut.a` and `cut.b` parts. The divider is
//! `effectControls.divider`; the popup's keys begin with `timeline.transitionSettings` (`start`
//! and `end` included), and the duration form uses `transitionDuration.value`, `.ok` and
//! `.cancel`.

use craft::behavior::Axis;
use craft::behavior::dock::SplitSize;
use craft::behavior::{EditEvent, IconId, Mixed};
use craft::timeline::{
    ClipId as TimelineClipId, ClipInfo, FollowMode, TimeFormat, TimeRange, TimeView, TrackId as TimelineTrackId,
    ui::{
        ClipFill, Overlay, PressView, TimecodeField, TimelineRuler, TimelineView, TransitionEdit, TransitionEnds, TransitionFace, TransitionInfo,
        TransitionKind, TransitionLane,
    },
};
use craft::ui::buttons::{Button, IconButton};
use craft::ui::choice::Checkbox;
use craft::ui::contract::overlay::Anchor;
use craft::ui::contract::{Bind, Entry, LabelScheme, LeastWidth, Outcome as _, Props as _, Scroll, Show as _, ShowContainer as _, SizeLimits, Sizing};
use craft::ui::display::{Divider, Shade, Text};
use craft::ui::docking::{DockSizes, SourceKind, SplitArea, SplitFramesCx, tree::FrameRules};
use craft::ui::form::{Field, FieldDecimals, FieldGroup, SliderField, SliderFieldLayout};
use craft::ui::layout_components::Stack;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamResult};
use craft::ui::pickers::Select;
use craft::ui::popover::Popover;
use craft::ui::runtime::env::{Env, UnitKind};
use craft::ui::style::TypeRole;
use craft::ui::value_drag::ScalarKeyPolicy;
use egui::{Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use filmcraft_edit::transitions::{self as trn, Alignment};
use filmcraft_project::{ParamValue, Transition, TransitionId};
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde_json::json;

use crate::FilmcraftApp;
use crate::frames::{FrameKey, Target};

// the same sizes as the clip view's (`effect_controls.rs`), so the two look alike
const MIN_LIST_W: f32 = 260.0;
const MIN_LANE_W: f32 = 60.0;
const RULER_H: f32 = 24.0;
const BAR_H: f32 = 18.0;

/// The selected transition, when it still exists, with its alignment and how many frames it may
/// last at most (the clips it joins).
fn lookup(app: &FilmcraftApp, id: TransitionId) -> Option<(Transition, Alignment, i64)> {
    let seq = app.session.active_sequence()?;
    let rate = seq.settings.frame_rate.sane();
    seq.all_tracks().find_map(|tr| {
        let x = tr.transitions.iter().find(|x| x.id == id)?;
        let (lo, cut, hi) = trn::bounds(tr, x)?;
        let max = rate.frame_at(hi - lo).max(1);
        Some((x.clone(), trn::alignment(x, cut, rate.frame_duration()), max))
    })
}
/// The first selected transition that still exists.
pub fn selected(app: &FilmcraftApp) -> Option<TransitionId> {
    app.session.state.transition_selection.iter().copied().find(|id| lookup(app, *id).is_some())
}

/// Effect Controls for a selected transition.
pub fn effect_controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, id: TransitionId) {
    let Some(_) = lookup(app, id) else {
        Text::new(tl!("(no clip selected)")).shade(Shade::Faint).show(ui);
        return;
    };
    let rect = ui.max_rect();
    let gap = DockSizes::of(ui.ctx()).gap;
    let width = rect.width();
    let requested = if app.ui.effect_controls_split > 0.0 { app.ui.effect_controls_split } else { width * 0.58 };
    let list_width = super::effect_controls::list_width(requested, width);
    let room = (width - gap).max(1.0);
    if width < MIN_LIST_W + MIN_LANE_W + gap || width - gap - list_width < MIN_LANE_W / 2.0 || rect.height() < RULER_H + 3.0 * BAR_H {
        settings(app, ui, id);
        return;
    }
    let limits = |_: &u8| SizeLimits::default();
    let stripless = |_: &u8| true;
    let rules = FrameRules::new(&limits).stripless(&stripless);
    let source_key = |kind: &SourceKind<u8>| match kind {
        SourceKind::Divider(_) => Some(std::sync::Arc::from("effectControls.divider")),
        _ => None,
    };
    let output = SplitArea::pair(tl!("Transition controls"), Axis::X, (0u8, 1u8), SplitSize::Ratio(list_width / room), rules, 0)
        .source_key(&source_key)
        .show_at(ui, rect, |ui, body| {
            for (side, frame) in body.group_frames::<u8>() {
                if side == 0 {
                    Stack::new().show_at(ui, frame, |ui, _| settings(app, ui, id));
                } else {
                    timeline(app, ui, frame, id);
                }
            }
        });
    // The pair is given a ratio, so its edits come back as one.
    for event in &output.output.pair_size() {
        if let Some(SplitSize::Ratio(share)) = event.value() {
            app.ui.effect_controls_split = super::effect_controls::list_width(*share * room, width);
        }
    }
}

/// The settings form, a panel's pad in from the panel's edges as production's stood.
fn settings(app: &mut FilmcraftApp, ui: &mut egui::Ui, id: TransitionId) {
    Stack::new().pad(craft::ui::contract::Pad::Regular).fill().show(ui, |ui, _| settings_form(app, ui, id));
}

fn settings_form(app: &mut FilmcraftApp, ui: &mut egui::Ui, id: TransitionId) {
    let Some((x, ..)) = lookup(app, id) else { return };
    let seq_name = app.session.state.active_sequence.and_then(|i| app.session.project.item(i)).map(|i| i.name.clone()).unwrap_or_default();
    Text::new(format!("{seq_name} · {}", name_of(&x))).shade(Shade::Muted).show(ui);
    Stack::new().fill().scroll(Scroll::vertical()).show(ui, |ui, _| {
        previews(app, ui, id, "effectControls.transition");
        Divider::horizontal().show(ui);
        fields(app, ui, id, "effectControls.transition");
    });
}

/// The A/B previews above a transition's Effect Controls: an A-roll card for the outgoing clip and
/// a B-roll card for the incoming one, showing the clips' own frames at the transition's start
/// and end when **Show Actual Sources** is on (otherwise plain cards), plus that option's check
/// box. [Fork]
fn previews(app: &mut FilmcraftApp, ui: &mut egui::Ui, id: TransitionId, key: &'static str) {
    let Some((x, ..)) = lookup(app, id) else { return };
    let Some(seq) = app.session.active_sequence() else { return };
    let Some(track) = seq.all_tracks().find(|tr| tr.transitions.iter().any(|x| x.id == id)) else { return };
    let rate = seq.settings.frame_rate.sane();
    let frame = rate.frame_duration();
    let (seq_w, seq_h) = (seq.settings.width, seq.settings.height);
    let clip_at = |clip: Option<filmcraft_project::ClipId>, at: Tick| -> Option<(filmcraft_project::TrackItem, Tick)> {
        let item = track.item(clip?)?;
        let last = (item.end() - frame).max(item.start);
        let t = at.clamp(item.start, last);
        Some((item.clone(), item.source_time_at(t)))
    };
    let sides = [clip_at(x.from, x.start), clip_at(x.to, x.end() - frame)];
    let width = ui.available_width().max(120.0);
    let gap = 6.0;
    let aspect = if seq_w > 0 && seq_h > 0 { seq_w as f32 / seq_h as f32 } else { 16.0 / 9.0 };
    let card_w = ((width - gap) * 0.5).max(40.0);
    let card_h = (card_w / aspect).clamp(44.0, 72.0);
    let (row, _) = ui.allocate_exact_size(vec2(card_w * 2.0 + gap, card_h), Sense::hover());
    let cards = [Rect::from_min_size(row.min, vec2(card_w, card_h)), Rect::from_min_size(pos2(row.min.x + card_w + gap, row.min.y), vec2(card_w, card_h))];
    let show = app.ui.transition_show_sources;
    let thumb_w = ((card_w * ui.ctx().pixels_per_point()).round() as u32).clamp(48, 320);
    let textures: Vec<Option<(egui::TextureId, egui::Vec2)>> = sides
        .iter()
        .map(|side| match side {
            Some((item, time)) if show => app.thumbnail(ui.ctx(), item.item, *time, thumb_w),
            _ => None,
        })
        .collect();
    let env = Env::of(ui);
    let tokens = env.tokens.tokens();
    let color = |c: craft::theme::Rgba| Color32::from_rgba_unmultiplied(c.0[0], c.0[1], c.0[2], c.0[3]);
    let (bg, border, muted) = (color(tokens.color.surface.sunken), color(tokens.color.line.border), color(tokens.color.text.muted));
    let painter = ui.painter_at(row);
    let labels = [("a", tl!("A-roll")), ("b", tl!("B-roll"))];
    for ((rect, (part, label)), texture) in cards.into_iter().zip(labels).zip(textures) {
        painter.rect_filled(rect, 4.0, bg);
        if let Some((tex, size)) = texture {
            let aspect = (size.x / size.y.max(1.0)).max(0.01);
            let inner = rect.shrink(1.0);
            let w = inner.width().min(inner.height() * aspect);
            let h = w / aspect;
            let pic = Rect::from_center_size(inner.center(), vec2(w, h));
            painter.image(tex, pic, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        } else {
            let letter = label.chars().next().map(String::from).unwrap_or_default();
            painter.text(rect.center(), Align2::CENTER_CENTER, letter, FontId::proportional(28.0), muted);
        }
        let strip = Rect::from_min_max(pos2(rect.min.x, rect.max.y - 18.0), rect.max);
        painter.rect_filled(strip, 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, 150));
        painter.text(pos2(rect.min.x + 6.0, rect.max.y - 4.0), Align2::LEFT_BOTTOM, label, FontId::proportional(11.0), Color32::WHITE);
        painter.rect_stroke(rect, 4.0, Stroke::new(1.0, border), StrokeKind::Inside);
        crate::automation::access_region(ui, &format!("{key}.ab.{part}"), rect, label);
    }
    let is_audio = x.effect.def().is_some_and(|d| d.kind == filmcraft_project::EffectKind::AudioTransition);
    if !is_audio {
        transition_preview(app, ui, id, key, &x);
    }
    let mut show = app.ui.transition_show_sources;
    let mut toggled = None;
    Field::new(tl!("Show Actual Sources")).sizing(Sizing::Content).show(ui, |ui, _| {
        let shown = Checkbox::new(Bind::bound(&mut show)).sizing(Sizing::Content).automation_key(format!("{key}.showSources")).show(ui);
        for event in &shown.events {
            let next = match event {
                EditEvent::Begin { before: Mixed::Same(v), .. } => *v,
                _ => event.value().copied().unwrap_or(show),
            };
            toggled = Some(next);
        }
    });
    if let Some(next) = toggled {
        app.ui.transition_show_sources = next;
    }
}

const PREVIEW_TEXTURE: &str = "transition-preview";
const PREVIEW_HEIGHT: f32 = 64.0;

/// The animated transition preview: a small sequence frame inside the transition's span, a
/// **Play the Transition** button that walks the span at the transition's duration without moving
/// the playhead, and the effect progress percent shown. Video transitions only. [Fork]
fn transition_preview(app: &mut FilmcraftApp, ui: &mut egui::Ui, id: TransitionId, key: &'static str, x: &Transition) {
    let Some(seq_id) = app.session.state.active_sequence else { return };
    let Some(seq) = app.session.active_sequence() else { return };
    let rate = seq.settings.frame_rate.sane();
    let frame_duration = rate.frame_duration();
    let (seq_w, seq_h) = (seq.settings.width.max(1), seq.settings.height.max(1));
    let span = x.duration.max(frame_duration).max(Tick(1));
    let now = app.now();
    let playhead = app.session.playhead();
    let state = &mut app.ui.transition_preview;
    if state.transition != Some(id.0) {
        *state = crate::state::TransitionPreviewState { transition: Some(id.0), ..Default::default() };
    }
    if state.playing {
        let elapsed = (now - state.started).max(0.0);
        if state.duration <= 0.0 || elapsed >= state.duration {
            state.playing = false;
            state.fraction = Some(1.0);
        } else {
            state.fraction = Some((elapsed / state.duration).clamp(0.0, 1.0) as f32);
        }
    }
    let playing = state.playing;
    let fraction = if playing {
        state.fraction.unwrap_or(0.0)
    } else {
        state
            .fraction
            .unwrap_or_else(|| if x.range().contains(playhead) { (((playhead - x.start).0 as f64) / span.0 as f64).clamp(0.0, 1.0) as f32 } else { 0.5 })
    };
    let percent = (x.progress_at_fraction(f64::from(fraction)) * 100.0).clamp(0.0, 100.0).round() as i32;
    let width = ui.available_width().max(120.0);
    let aspect = seq_w as f32 / seq_h as f32;
    let preview_w = (PREVIEW_HEIGHT * aspect).min(width * 0.5).max(72.0);
    let t = x.start + Tick((span.0 as f64 * f64::from(fraction)).round() as i64);
    let last_frame = (x.end() - frame_duration).max(x.start);
    let frame = rate.frame_at(t.clamp(x.start, last_frame));
    let scale = crate::panels::monitor::quantize_scale((preview_w * ui.ctx().pixels_per_point() / seq_w as f32).clamp(1.0 / 32.0, 1.0));
    let size_key = (scale * 1000.0) as u32;
    let revision = app.session.render_revision();
    let frame_key = FrameKey { target: Target::Sequence(seq_id), frame, size: size_key, revision, draft: false };
    if app.texture_key(PREVIEW_TEXTURE).is_some_and(|old| old.target != frame_key.target) {
        app.textures.remove(PREVIEW_TEXTURE);
    }
    let project = app.session.project.clone();
    // An independent picture beside the monitors: cached frames are hits and a slow frame still
    // rendering is not cancelled by the next preview frame.
    app.frames.request_shown(frame_key, rate.tick_of(frame), scale, &project, 3);
    let max_back = if playing { 4 } else { 0 };
    let ready = (0..=max_back).find_map(|d| {
        let k = FrameKey { frame: frame - d, ..frame_key };
        app.frames.get(&k).map(|img| (k, img))
    });
    let texture = match ready {
        Some((k, img)) => Some(app.texture_for(ui.ctx(), PREVIEW_TEXTURE, k, &img)),
        None => app.texture_existing(PREVIEW_TEXTURE).map(|(id, _)| id),
    };
    let mut clicked = false;
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(preview_w, PREVIEW_HEIGHT), Sense::hover());
        let env = Env::of(ui);
        let tokens = env.tokens.tokens();
        let color = |c: craft::theme::Rgba| Color32::from_rgba_unmultiplied(c.0[0], c.0[1], c.0[2], c.0[3]);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, Color32::BLACK);
        if let Some(tex) = texture {
            let pic = crate::panels::monitor::fit(rect.shrink(1.0), seq_w as f32, seq_h as f32);
            painter.image(tex, pic, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        } else {
            painter.text(rect.center(), Align2::CENTER_CENTER, tl!("Preparing the preview…"), FontId::proportional(11.0), color(tokens.color.text.muted));
        }
        painter.rect_stroke(rect, 4.0, Stroke::new(1.0, color(tokens.color.line.border)), StrokeKind::Inside);
        crate::automation::access_region(ui, &format!("{key}.preview"), rect, tl!("Transition preview"));
        Stack::new().show(ui, |ui, _| {
            let label = if playing { tl!("Stop the Transition") } else { tl!("Play the Transition") };
            if Button::new(label.to_string()).automation_key(format!("{key}.play")).show(ui).clicks > 0 {
                clicked = true;
            }
            Text::new(tlf!("Preview {percent}%", percent)).shade(Shade::Muted).automation_key(format!("{key}.previewPosition")).show(ui);
        });
    });
    if clicked {
        let state = &mut app.ui.transition_preview;
        if state.playing {
            state.playing = false;
        } else {
            state.playing = true;
            state.started = now;
            state.duration = (span.0 as f64 / TICKS_PER_SECOND as f64).clamp(0.2, 30.0);
            state.fraction = Some(0.0);
        }
        ui.ctx().request_repaint();
    }
    if playing {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
    }
}

/// One of the two Start/End progress sliders of a transition: percent of the transition already
/// complete at its first or last frame. Holding Shift moves both sliders together by the same
/// amount, keeping the selected sub-range's length. [Fork]
fn progress_slider(app: &mut FilmcraftApp, ui: &mut egui::Ui, id: TransitionId, key: &'static str, x: &Transition, start: bool) {
    let (mut current_start, mut current_end) = x.progress_range();
    let (label, part, value) = if start { (tl!("Start"), "start", current_start) } else { (tl!("End"), "end", current_end) };
    let slider = || {
        SliderField::new(label.to_string(), Bind::given(value), 0.0..=100.0)
            .unit_kind(UnitKind::Percent)
            .step(1.0)
            .layout(SliderFieldLayout::Inline)
            .field_decimals(FieldDecimals::Step)
            .field_sizing(Sizing::Content)
            .select_on_focus()
            .key_policy(ScalarKeyPolicy::new(1.0))
            .automation_key(format!("{key}.{part}"))
    };
    let Some(edit) = Field::new(label.to_string()).show(ui, |ui, _| slider().show(ui).edit).inner else { return };
    let shift = ui.input(|i| i.modifiers.shift);
    for event in &edit.events {
        let proposed = match event {
            EditEvent::Begin { before: Mixed::Same(v), .. } => *v,
            _ => event.value().copied().unwrap_or(value),
        };
        let width = current_end - current_start;
        let (new_start, new_end) = if start {
            if shift {
                let ns = proposed.clamp(0.0, 100.0 - width);
                (ns, ns + width)
            } else {
                (proposed.clamp(0.0, current_end), current_end)
            }
        } else if shift {
            let ne = proposed.clamp(width, 100.0);
            (ne - width, ne)
        } else {
            (current_start, proposed.clamp(current_start, 100.0))
        };
        let params = json!({"transition": id.0, "progressStart": new_start, "progressEnd": new_end});
        if let Err(error) = crate::value_edit::run(app, event, "sequence.setTransition", params, &format!("transition:{}", id.0)) {
            app.ui.status = error;
        } else {
            (current_start, current_end) = (new_start, new_end);
        }
    }
}

fn mosaic_tiles(x: &Transition) -> bool {
    x.effect.effect == "mosaic_transition" && matches!(x.effect.param("grid").map(|p| &p.value), Some(ParamValue::Choice(1)))
}

/// Hide inactive rows without clearing their saved settings.
fn mosaic_row(x: &Transition, param: &str) -> bool {
    if !mosaic_tiles(x) {
        return matches!(param, "grid" | "block_size" | "dissolve");
    }
    let wipe = match x.effect.param("wipe").map(|p| &p.value) {
        Some(ParamValue::Choice(n)) => *n,
        _ => 0,
    };
    match param {
        "block_size" => false,
        "dissolve" => wipe == 0,
        "direction" => wipe == 1,
        "center" => wipe == 2,
        "overlap" | "variation" => wipe != 0,
        "light_angle" | "light_strength" => x.effect.f64_at("relief", Tick::ZERO) > 0.0,
        "tint_color" | "tint_variation" => x.effect.f64_at("tint_amount", Tick::ZERO) > 0.0,
        "outline_color" | "outline_opacity" => x.effect.f64_at("outline_width", Tick::ZERO) > 0.0,
        _ => true,
    }
}

fn tile_actions(app: &mut FilmcraftApp, ui: &mut egui::Ui, x: &Transition, key: &str) {
    use std::hash::{BuildHasher, RandomState};
    let mut set = |params| {
        if let Err(error) = app.session.execute("sequence.setTransition", json!({"transition": x.id.0, "params": params})) {
            app.ui.status = error.to_string();
        }
    };
    if Button::new(tl!("Reset Tile Count")).automation_key(format!("{key}.resetCount")).show(ui).clicks > 0 {
        set(json!({"tile_count": 8}));
    }
    if (mosaic_row(x, "tint_color") || mosaic_row(x, "outline_color"))
        && Button::new(tl!("Randomize Colors")).automation_key(format!("{key}.randomizeColors")).show(ui).clicks > 0
    {
        let random = RandomState::new();
        let mut params = json!({});
        for name in ["tint_color", "outline_color"] {
            if mosaic_row(x, name) {
                let rgb = random.hash_one(name).to_le_bytes();
                params[name] = json!([rgb[0], rgb[1], rgb[2]].map(|v| f32::from(v) / 255.0));
            }
        }
        set(params);
    }
}

fn name_of(x: &Transition) -> String {
    x.effect.def().map_or(x.effect.effect.as_str(), |d| d.name).to_string()
}

/// The popup a right-click on a transition in the Timeline opens at `anchor`: its settings. Whether it stays open.
pub(super) fn popup(app: &mut FilmcraftApp, ui: &mut egui::Ui, id: TransitionId, anchor: &Anchor) -> bool {
    let Some((x, ..)) = lookup(app, id) else { return false };
    let mut open = true;
    let popover = Popover::new(tl!("Transition settings"), Bind::bound(&mut open))
        .automation_key("timeline.transitionSettings")
        .overlay(|overlay| overlay.anchor(anchor.clone()))
        .least_width(LeastWidth::Popover);
    let _ = popover.show(ui, |ui, _| {
        Text::new(name_of(&x)).role(TypeRole::Title).show(ui);
        if mosaic_tiles(&x) {
            Stack::new().scroll(Scroll::vertical()).show(ui, |ui, _| fields(app, ui, id, "timeline.transitionSettings"));
        } else {
            fields(app, ui, id, "timeline.transitionSettings");
        }
    });
    open
}

/// The settings of transition `id`, each applied as it changes, with the automation keys under `key`.
fn fields(app: &mut FilmcraftApp, ui: &mut egui::Ui, id: TransitionId, key: &'static str) {
    use filmcraft_project::{
        ParamValue::{Bool, Choice},
        vtransition::{STRETCH_CUSTOM, cube_field, plateau_lift, plateau_step_field, repeated_roll},
    };
    let Some((x, align, max_frames)) = lookup(app, id) else { return };
    let Some(seq) = app.session.active_sequence() else { return };
    let (rate, drop_frame) = (seq.settings.frame_rate.sane(), seq.settings.drop_frame);
    let center = [f64::from(seq.settings.width) * 0.5, f64::from(seq.settings.height) * 0.5];
    let radial = x.effect.effect == "radial_wipe";
    let iris = radial && matches!(x.effect.param("style").map(|p| &p.value), Some(Choice(1)));
    let def = x.effect.def();
    let one_sided = x.from.is_none() || x.to.is_none();
    FieldGroup::new(tl!("Transition settings")).labels(LabelScheme::Inspector).show(ui, |ui, _| {
        // Each control starts at the value column; the alignment menu and the check box are as wide as their content.
        Field::new(tl!("Duration")).show(ui, |ui, _| {
            let mut duration = x.duration;
            let format = TimeFormat::timecode(rate).drop_frame(drop_frame);
            // A boxed field as wide as its timecode, as production's.
            let shown = TimecodeField::new(tl!("Duration"), Bind::bound(&mut duration), format)
                .sizing(Sizing::Content)
                .min(rate.tick_of(1))
                .max(rate.tick_of(max_frames))
                .automation_key(format!("{key}.duration"))
                .show(ui);
            for event in &shown.edit.events {
                let frames = rate.frame_at(event.value().copied().unwrap_or(x.duration));
                if let Err(error) =
                    crate::value_edit::run(app, event, "sequence.setTransition", json!({"transition": id.0, "frames": frames}), &format!("transition:{}", id.0))
                {
                    app.ui.status = error;
                }
            }
        });
        Divider::horizontal().show(ui);
        Field::new(tl!("Alignment")).sizing(Sizing::Content).show(ui, |ui, _| {
            let entries: Vec<_> = Alignment::MENU
                .into_iter()
                .enumerate()
                .map(|(i, a)| Entry::new(i as u8, crate::i18n::t(a.label()).to_string()).key(format!("option.{}", a.id())))
                .collect();
            let mut value = Alignment::MENU.iter().position(|a| *a == align).map_or(3, |i| i as u8);
            let shown = Select::new(tl!("Alignment"), Bind::bound(&mut value), &entries)
                .placeholder(crate::i18n::t(Alignment::Custom.label()).to_string())
                .sizing(Sizing::Content)
                .enabled(!one_sided)
                .automation_key(format!("{key}.alignment"))
                .show(ui);
            for event in &shown.events {
                let a = event.value().and_then(|v| Alignment::MENU.get(usize::from(*v))).copied().unwrap_or(align);
                if let Err(error) =
                    crate::value_edit::run(app, event, "sequence.setTransition", json!({"transition": id.0, "align": a.id()}), &format!("transition:{}", id.0))
                {
                    app.ui.status = error;
                }
            }
        });
        Divider::horizontal().show(ui);
        Field::new(tl!("Reverse")).sizing(Sizing::Content).show(ui, |ui, _| {
            let mut reverse = x.reverse;
            let shown = Checkbox::new(Bind::bound(&mut reverse)).sizing(Sizing::Content).automation_key(format!("{key}.reverse")).show(ui);
            for event in &shown.events {
                let reverse = event.value().copied().unwrap_or(x.reverse);
                if let Err(error) = crate::value_edit::run(
                    app,
                    event,
                    "sequence.setTransition",
                    json!({"transition": id.0, "reverse": reverse}),
                    &format!("transition:{}", id.0),
                ) {
                    app.ui.status = error;
                }
            }
        });
        Divider::horizontal().show(ui);
        progress_slider(app, ui, id, key, &x, true);
        progress_slider(app, ui, id, key, &x, false);
        Divider::horizontal().show(ui);
        let plateau = x.effect.effect == "plateau_wipe";
        let roll = x.effect.effect == "roll_3d";
        for pd in def.map(|d| d.params.as_slice()).unwrap_or(&[]) {
            if roll && pd.id != "style" && cube_field(pd.id) == repeated_roll(&x.effect) {
                continue;
            }
            if plateau && pd.id != "style" && plateau_step_field(pd.id) == plateau_lift(&x.effect) {
                continue;
            }
            if x.effect.effect == "stretch_wipe" && pd.id == "angle" && !matches!(x.effect.param("direction").map(|p| &p.value), Some(Choice(STRETCH_CUSTOM))) {
                continue;
            }
            if x.effect.effect == "mosaic_transition" && !mosaic_row(&x, pd.id) {
                continue;
            }
            if radial && ((iris && pd.id == "corner") || (!iris && matches!(pd.id, "center" | "angle" | "roundness"))) {
                continue;
            }
            let value = x.effect.params.get(pd.id).map_or_else(|| x.effect.missing_value(pd), |p| &p.value);
            // Match the renderer's f32 coordinates when editing one axis of a radial
            // Mosaic. Preserve the original precision of any usable coordinate.
            let midpoint;
            let value = if mosaic_tiles(&x)
                && pd.id == "center"
                && let ParamValue::Vec2(p) = value
            {
                let x = if (p.x as f32).is_finite() { p.x } else { center[0] };
                let y = if (p.y as f32).is_finite() { p.y } else { center[1] };
                midpoint = ParamValue::Vec2(filmcraft_geom::Vec2::new(x, y));
                &midpoint
            } else {
                value
            };
            let label = crate::i18n::t(pd.label);
            let mut reset = false;
            let mut field = Field::new(label.to_string());
            if (x.effect.effect == "flicker" && matches!(pd.id, "hold_frames" | "blend"))
                || (x.effect.effect == "liquid_distortion" && pd.id == "dissolve_duration")
                || (iris && matches!(pd.id, "center" | "roundness"))
                || (plateau && matches!(pd.id, "lift_a" | "lift_b"))
            {
                field = field.trailing(|ui, _| {
                    let name = format!("{} {label}", tl!("Reset"));
                    reset = IconButton::new(IconId::new("reset"))
                        .label(name.clone())
                        .tooltip(name)
                        .automation_key(format!("{key}.param.{}.reset", pd.id))
                        .show(ui)
                        .clicks
                        > 0;
                });
            }
            let disabled = (plateau || roll) && pd.id == "motion_blur" && matches!(x.effect.param("blur_enabled").map(|p| &p.value), Some(Bool(false)));
            let draw = |ui: &mut egui::Ui| {
                field.show(ui, |ui, _| {
                    let target = super::effect_controls::values::ParamTarget::Transition { id, key, bound_center: iris };
                    super::effect_controls::values::show(app, ui, &target, pd, value);
                });
            };
            if disabled || (iris && pd.id == "angle" && x.effect.f64_at("roundness", filmcraft_time::Tick::ZERO) >= 100.0) {
                ui.add_enabled_ui(false, draw);
            } else {
                draw(ui);
            }
            if reset {
                let default = if pd.id == "center" { json!(center) } else { json!(pd.default.as_f64()) };
                if let Err(error) = app.session.execute("sequence.setTransition", json!({"transition": id.0, "params": {(pd.id): default}})) {
                    app.ui.status = error.to_string();
                }
            }
            if pd.id == "tile_count" && mosaic_tiles(&x) {
                tile_actions(app, ui, &x, key);
            }
            Divider::horizontal().show(ui);
        }
    });
    if Button::new(tl!("Reset")).automation_key(format!("{key}.reset")).show(ui).clicks > 0
        && let Err(error) = app.session.execute("sequence.setTransition", json!({"transition": id.0, "reset": true}))
    {
        app.ui.status = error.to_string();
    }
}

fn clip_info(track: u64, item: &filmcraft_project::TrackItem) -> ClipInfo<'_> {
    ClipInfo {
        id: TimelineClipId(item.id.0),
        track: TimelineTrackId(track),
        range: TimeRange::from_bounds(item.start, item.end()),
        name: &item.name,
        label: None,
        enabled: item.enabled,
        source: None,
        ..Default::default()
    }
}

/// The selected transition's ruler and A/B lane share one time axis.
fn timeline(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, id: TransitionId) {
    let Some(seq) = app.session.active_sequence() else { return };
    let Some(track) = seq.all_tracks().find(|tr| tr.transitions.iter().any(|x| x.id == id)) else { return };
    let Some(x) = track.transitions.iter().find(|x| x.id == id) else { return };
    let Some((lo, cut, hi)) = trn::bounds(track, x) else { return };
    let rate = seq.settings.frame_rate.sane();
    let format = TimeFormat::timecode(rate).drop_frame(seq.settings.drop_frame).display(seq.settings.display);
    let half = x.duration.max(rate.frame_duration()).max(Tick(1)).mul_ratio(3, 2);
    let view_range = TimeRange::from_bounds(cut - half, cut + half);
    let ends = match (x.from, x.to) {
        (None, _) => TransitionEnds::NoOutgoing,
        (_, None) => TransitionEnds::NoIncoming,
        _ => TransitionEnds::Both,
    };
    let kind =
        if x.effect.def().is_some_and(|d| d.kind == filmcraft_project::EffectKind::AudioTransition) { TransitionKind::Audio } else { TransitionKind::Video };
    let name = x.effect.def().map_or(x.effect.effect.as_str(), |d| d.name);
    let (left, right) = (x.from, x.to);
    let roll = match (left, right) {
        (Some(a), Some(b)) => {
            // the roll stays within the clips the transition joins, so their reach bounds the probe
            let low = filmcraft_engine::commands::roll_delta(&app.session, a, b, lo - cut).unwrap_or(Tick::ZERO);
            let high = filmcraft_engine::commands::roll_delta(&app.session, a, b, hi - cut).unwrap_or(Tick::ZERO);
            TimeRange::from_bounds(cut + low, cut + high)
        }
        _ => TimeRange::from_bounds(cut, cut),
    };
    let info = TransitionInfo::new(id.0, TimeRange::from_bounds(x.start, x.end()), cut)
        .name(crate::i18n::t(name).to_string())
        .selected(true)
        .kind(kind)
        .reach(TimeRange::from_bounds(lo, hi))
        .roll(roll)
        .ends(ends);
    let a = left.and_then(|id| track.item(id)).map(|item| clip_info(track.id.0, item));
    let b = right.and_then(|id| track.item(id)).map(|item| clip_info(track.id.0, item));
    let mut view = TimeView::fit(view_range, rect.width(), 0.0);
    let mut playhead = app.session.playhead();
    // the playhead's line runs from the ruler down the whole timeline, as production's
    let overlay = Overlay::default();
    let output = TimelineView::new(tl!("Transition timeline"), Bind::bound(&mut view), format, hi)
        .strip()
        .follow(FollowMode::None, false, playhead)
        .press_view(PressView::Held)
        .overlay(&overlay)
        .show_at(ui, rect, |ui, _| {
            overlay.panes(ui.max_rect(), ui.max_rect().left());
            Stack::new()
                .show(ui, |ui, _| {
                    let ruler =
                        TimelineRuler::new(tl!("Time ruler"), Bind::bound(&mut playhead)).automation_key("effectControls.transition.timeline.ruler").show(ui);
                    // the clips stand for where they sit, and the one transition here is outlined, not crossed
                    let lane = TransitionLane::new(tl!("Transition"), &info, a.as_ref(), b.as_ref())
                        .fill(ClipFill::Neutral)
                        .face(TransitionFace::Outlined)
                        .automation_key("effectControls.transition.timeline")
                        .show(ui);
                    (ruler, lane)
                })
                .inner
        })
        .inner
        .flatten();
    let Some((ruler, lane)) = output else { return };
    if ruler.playhead.events.iter().any(|event| event.value().is_some()) {
        app.stop_for_scrub();
        app.session.set_playhead(playhead.max(Tick::ZERO));
    }
    let Some(edit) = lane.edit else { return };
    // a Begin names its gesture's kind by the value it starts from; a Cancel by the value it restores
    let carried = match &edit {
        EditEvent::Begin { before: Mixed::Same(value), .. } => Some(value),
        event => event.landed(),
    };
    match carried {
        Some(TransitionEdit::Span { span, .. }) => {
            let params = json!({"transition": id.0, "start": span.start.0, "duration": span.duration.0});
            let event = edit.clone().map(|_| params.clone());
            if let Err(error) = crate::value_edit::run(app, &event, "sequence.setTransition", params, &format!("transition:{}", id.0)) {
                app.ui.status = error;
            }
        }
        // the roll is previewed by the lane while it runs; the engine rolls once, on release
        Some(TransitionEdit::Roll { .. }) => {
            if let EditEvent::Commit { after: TransitionEdit::Roll { delta, .. }, .. } | EditEvent::Set { after: TransitionEdit::Roll { delta, .. }, .. } =
                &edit
                && let Err(error) = app.session.execute("timeline.roll", json!({"left": left.map(|id| id.0), "right": right.map(|id| id.0), "delta": delta.0}))
            {
                app.ui.status = error.to_string();
            }
        }
        _ => {}
    }
}

/// Double-click a transition in the Timeline: Set Transition Duration.
pub fn open_duration(app: &mut FilmcraftApp, ctx: &egui::Context, id: TransitionId) {
    let Some((x, _, max_frames)) = lookup(app, id) else { return };
    let Some(seq) = app.session.active_sequence() else { return };
    let rate = seq.settings.frame_rate.sane();
    let format = TimeFormat::timecode(rate).drop_frame(seq.settings.drop_frame);
    let frames = rate.frame_at(x.duration).max(1);
    if let Err(error) = app.session.execute("timeline.select", json!({"transitions": [id.0]})) {
        app.ui.status = error.to_string();
    }
    let fields = DialogFields::from_pairs([("value", frames)]);
    let form = HostedParamDialog::command(ctx, "transitionDuration", fields, move |fields| {
        let row = Param::custom("value", tl!("Duration"), move |ui, fields, cx| {
            let frames = fields.int("value").unwrap_or(1).clamp(1, max_frames);
            let mut time = rate.tick_of(frames);
            let mut field = TimecodeField::new(tl!("Duration"), Bind::bound(&mut time), format).min(rate.tick_of(1)).max(rate.tick_of(max_frames));
            if let Some(key) = cx.part_key("value") {
                field = field.automation_key(key);
            }
            let shown = field.show(ui);
            fields.set("value", rate.frame_at(time).clamp(1, max_frames));
            shown.response().clone()
        });
        ParamDialog::command("transitionDuration", tl!("Set Transition Duration"), vec![row]).values(Bind::bound(fields))
    });
    if let Err(error) = crate::panels::command_forms::open(app, ctx, form, Box::new(DurationOwner { id })) {
        app.ui.status = error;
    }
}

struct DurationOwner {
    id: TransitionId,
}

impl crate::panels::command_forms::FormOwner for DurationOwner {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> crate::panels::command_forms::Accepted {
        use crate::panels::command_forms::Accepted;
        let Some((transition, _, max_frames)) = lookup(app, self.id) else { return Accepted::Close };
        let Some(seq) = app.session.active_sequence() else { return Accepted::Close };
        let rate = seq.settings.frame_rate.sane();
        let Some(frames) = result.fields.int("value") else { return Accepted::Refused(tl!("Invalid duration").to_string()) };
        let frames = frames.clamp(1, max_frames);
        if frames == rate.frame_at(transition.duration) {
            return Accepted::Close;
        }
        match app.session.execute("sequence.setTransition", json!({"transition": self.id.0, "frames": frames})) {
            Ok(_) => Accepted::Close,
            Err(error) => Accepted::Refused(error.to_string()),
        }
    }
}
