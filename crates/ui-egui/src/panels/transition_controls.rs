//! Effect Controls for a selected transition and its Set Transition Duration form.
//!
//! The settings edit the duration, alignment, direction and effect parameters. The adjacent
//! timeline shows the outgoing clip, transition, incoming clip, cut and ruler; its span edits
//! change the transition, while a cut drag rolls the clips together on release. A right-click on a transition in the
//! Timeline opens the same settings in a popup.
//!
//! Automation keys begin with `effectControls.transition`: `duration`, `alignment` and its
//! `option.<id>` parts, `reverse`, `reset`, `param.<id>`, and `timeline` with its `ruler`, `a`,
//! `b`, `span`, `span.in`, `span.out`, `cut`, `cut.a` and `cut.b` parts. The divider is
//! `effectControls.divider`; the popup's keys begin with `timeline.transitionSettings`, and the duration form uses `transitionDuration.value`, `.ok` and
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
use craft::ui::form::{Field, FieldGroup};
use craft::ui::layout_components::Stack;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamResult};
use craft::ui::pickers::Select;
use craft::ui::popover::Popover;
use craft::ui::style::TypeRole;
use egui::Rect;
use filmcraft_edit::transitions::{self as trn, Alignment};
use filmcraft_project::{Transition, TransitionId};
use filmcraft_time::Tick;
use serde_json::json;

use crate::FilmcraftApp;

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
    Stack::new().fill().scroll(Scroll::vertical()).show(ui, |ui, _| fields(app, ui, id, "effectControls.transition"));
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
        fields(app, ui, id, "timeline.transitionSettings");
    });
    open
}

/// Keep stored values in dormant controls when switching transition styles.
fn visible_parameter(effect: &filmcraft_project::EffectInstance, id: &str) -> bool {
    use filmcraft_project::ParamValue::Choice;
    let style = match effect.param("style").map(|p| &p.value) {
        Some(Choice(n)) => *n,
        _ => 0,
    };
    match (effect.effect.as_str(), id) {
        (_, "style") | ("radial_blur" | "ray" | "zoom_blur", "center") | ("stripe", "color") => true,
        ("stripe", "center") => style == 2,
        ("stripe", "lane_angle") => style == 1,
        ("stripe", "stripes" | "angle") => style == 0,
        ("stripe", _) => matches!(style, 1 | 2),
        ("radial_blur", "angle") | ("ray", "amount" | "length") | ("solarize", "amount") | ("phosphor", "color" | "decay") => style != 1,
        ("zoom_blur", "strength") => style != 1,
        ("radial_blur" | "ray" | "solarize" | "phosphor" | "zoom_blur", _) => style == 1,
        ("light_sweep", "width" | "amount") => style != 1,
        ("light_sweep", "sweep_width" | "wipe_feather" | "intensity" | "reverse_direction") => style == 1,
        _ => true,
    }
}

/// The settings of transition `id`, each applied as it changes, with the automation keys under `key`.
fn fields(app: &mut FilmcraftApp, ui: &mut egui::Ui, id: TransitionId, key: &'static str) {
    use filmcraft_project::{
        ParamValue::{Bool, Choice},
        vtransition::{STRETCH_CUSTOM, plateau_lift, plateau_step_field},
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
        let plateau = x.effect.effect == "plateau_wipe";
        for pd in def.map(|d| d.params.as_slice()).unwrap_or(&[]) {
            if plateau && pd.id != "style" && plateau_step_field(pd.id) == plateau_lift(&x.effect) {
                continue;
            }
            if x.effect.effect == "stretch_wipe" && pd.id == "angle" && !matches!(x.effect.param("direction").map(|p| &p.value), Some(Choice(STRETCH_CUSTOM))) {
                continue;
            }
            if radial && ((iris && pd.id == "corner") || (!iris && matches!(pd.id, "center" | "angle" | "roundness"))) {
                continue;
            }
            if !visible_parameter(&x.effect, pd.id) {
                continue;
            }
            let inactive = x.effect.effect == "radial_blur"
                && pd.id == "variation"
                && !x.effect.param("slices").and_then(|p| p.value.as_f64()).is_some_and(|v| v.round() > 0.0);
            let value = x.effect.params.get(pd.id).map_or_else(|| x.effect.missing_value(pd), |p| &p.value);
            let label = crate::i18n::t(pd.label);
            let mut reset = false;
            let mut field = Field::new(label.to_string());
            if (iris && matches!(pd.id, "center" | "roundness"))
                || (!inactive
                    && matches!(
                        (x.effect.effect.as_str(), pd.id),
                        ("flicker", "hold_frames" | "blend")
                            | ("plateau_wipe", "lift_a" | "lift_b")
                            | ("cross_zoom" | "directional_blur_transition", "exposure")
                            | ("zoom_blur", "zoom_amount" | "zoom_direction" | "vertigo" | "blur_amount" | "aberration" | "exposure")
                            | ("burn_chroma" | "chroma_leak" | "flare" | "flash" | "glow", "dissolve_duration")
                            | ("glow", "intensity" | "highlights")
                            | ("light_leak", "spot_amount" | "spot_feather" | "light_duration" | "dissolve_duration")
                            | ("radial_blur", "blur_amount" | "turn_direction" | "slices" | "variation" | "dissolve_duration" | "exposure")
                            | ("ray", "ray_length" | "softness" | "angle" | "wipe_feather" | "colorize" | "exposure")
                            | (
                                "solarize",
                                "glow_amount"
                                    | "angle"
                                    | "length"
                                    | "thickness"
                                    | "red_gain"
                                    | "green_gain"
                                    | "blue_gain"
                                    | "contrast"
                                    | "desaturation"
                                    | "dissolve_duration"
                            )
                            | ("stripe", "lanes" | "lane_angle" | "timing_offset" | "length" | "thickness" | "edge_feather" | "colorize")
                            | ("phosphor", "softness" | "feather" | "colorize")
                            | ("light_sweep", "sweep_width" | "wipe_feather" | "intensity")
                            | ("lens_blur", "edges" | "roundness" | "rotation" | "fringe" | "gain")
                            | ("flash", "ease_in" | "ease_out")
                    ))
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
            let disabled = plateau && pd.id == "motion_blur" && matches!(x.effect.param("blur_enabled").map(|p| &p.value), Some(Bool(false)));
            let draw = |ui: &mut egui::Ui| {
                field.show(ui, |ui, _| {
                    let target = super::effect_controls::values::ParamTarget::Transition { id, key, bound_center: iris };
                    super::effect_controls::values::show(app, ui, &target, pd, value);
                });
            };
            if disabled || inactive || (iris && pd.id == "angle" && x.effect.f64_at("roundness", filmcraft_time::Tick::ZERO) >= 100.0) {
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
