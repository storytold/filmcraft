//! Effect Controls for the selected clip's effects and their keyframes.

use craft::ui::contract::{Props as _, ShowContainer as _, Sizing};
use craft::ui::runtime::env::with_env;
use craft::ui::sections::DropAction;
use egui::Rect;
#[cfg(test)]
use egui::vec2;
use filmcraft_project::{ClipId, EffectInstance, ItemKind, ParamDef, ParamValue, TrackItem, TrackKind};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::state::{KeyframeClipboardEntry, KeyframeRef};

pub(crate) mod graphs;
pub(crate) mod keys;
mod properties;
pub(crate) use properties::properties_panel;
pub(crate) mod rows;
pub(crate) mod values;
pub(crate) mod zoom;

/// One parameter of one effect on a clip: parameter `pd` of effect `idx` (`e`) on clip `clip` (`it`), or of that
/// effect's mask `mask`.
#[derive(Clone, Copy)]
pub(crate) struct ParamAt<'a> {
    pub(crate) clip: ClipId,
    pub(crate) it: &'a TrackItem,
    pub(crate) idx: usize,
    pub(crate) e: &'a EffectInstance,
    pub(crate) mask: Option<usize>,
    pub(crate) pd: &'a ParamDef,
}

/// Clamps the shared list width while leaving room for the keyframe lane.
pub(crate) fn list_width(requested: f32, width: f32) -> f32 {
    requested.clamp(260.0, (width - 70.0).max(260.0))
}

/// Timeline time at which the clip shows media time `m` (where a keyframe sits in the sequence).
pub(crate) fn timeline_time_of(it: &TrackItem, m: Tick) -> Tick {
    let offset = if it.reverse { it.source_out() - m - Tick(1) } else { m - it.source_in };
    it.start + Tick((offset.0 as f64 / it.speed.abs().max(1e-6)).round() as i64)
}

#[cfg(test)]
mod timeline_time_tests {
    use super::*;

    #[test]
    fn keyframe_timeline_coordinates_follow_trim_speed_and_reverse() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let mut it = session.active_sequence().unwrap().video_tracks[0].items[0].clone();
        it.start += Tick::from_seconds_f64(4.0);
        it.source_in += Tick::from_seconds_f64(3.0);
        for speed in [0.5, 1.0, 1.5, 2.0] {
            for reverse in [false, true] {
                it.speed = speed;
                it.reverse = reverse;
                for time in [it.start, it.start + Tick(it.duration.0 / 4), it.end() - session.sequence_rate().frame_duration()] {
                    let media = it.moving_source_time_at(time);
                    assert!((timeline_time_of(&it, media) - time).abs() <= Tick(2), "speed={speed}, reverse={reverse}");
                }
            }
        }
    }
}

/// The clip's media time the panel shows its values at: the playhead's, held inside the clip.
pub(crate) fn effect_time_now(it: &TrackItem, ph: Tick) -> Tick {
    it.effect_time_at(ph.clamp(it.start, (it.end() - Tick(1)).max(it.start)))
}

/// Select All in Effect Controls selects editable keys. If every key is inactive, the panel
/// still consumes the shortcut so the Timeline keeps its clip selection (#1241, #6247).
pub(crate) fn select_all_keyframes(app: &mut FilmcraftApp) -> bool {
    if app.ui.focused != crate::dock::PanelKind::EffectControls {
        return false;
    }
    let mut keys = Vec::new();
    let mut has_inactive_keys = false;
    let ph = app.session.playhead();
    for (clip, it, _) in selected_clips(app) {
        let mt = effect_time_now(&it, ph);
        for (effect, e) in it.effects.iter().enumerate() {
            let key = |param: &str, mask, time| KeyframeRef { clip: clip.0, effect, param: param.to_string(), mask, time };
            for (param, p) in &e.params {
                if p.keyframes.is_empty() {
                    continue;
                }
                if keys::param_disabled(&it, e, param, mt) {
                    has_inactive_keys = true;
                    continue;
                }
                keys.extend(p.keyframes.iter().map(|kf| key(param, None, kf.time)));
            }
            for (m, mask) in e.masks.iter().enumerate() {
                for param in filmcraft_project::mask::MASK_PARAMS {
                    keys.extend(mask.param(param).into_iter().flat_map(|p| &p.keyframes).map(|kf| key(param, Some(m), kf.time)));
                }
            }
        }
    }
    if keys.is_empty() && !has_inactive_keys {
        return false;
    }
    app.ui.keyframe_selection = keys;
    true
}

/// Copy selected Effect Controls keys to their own clipboard. This intentionally runs before the
/// Timeline's Edit ▸ Copy path so Ctrl/Cmd-C never also captures the selected graphic clip.
pub(crate) fn copy_keyframes(app: &mut FilmcraftApp) -> bool {
    if app.ui.focused != crate::dock::PanelKind::EffectControls || app.ui.keyframe_selection.is_empty() {
        return false;
    }
    let Some(sequence) = app.session.active_sequence() else { return false };
    let graphic_only = app.ui.keyframe_selection.iter().all(|reference| {
        sequence
            .find_item(ClipId(reference.clip))
            .and_then(|(_, item)| app.session.project.item(item.item))
            .is_some_and(|item| matches!(item.kind, ItemKind::Graphic { .. }))
    });
    if !graphic_only {
        app.ui.keyframe_clipboard.clear();
        app.ui.status = "Keyframe copy between clips currently supports Graphic clips only".into();
        return true;
    }
    let mut saved = Vec::new();
    for reference in &app.ui.keyframe_selection {
        let Some((_, item)) = sequence.find_item(ClipId(reference.clip)) else { continue };
        let Some(effect) = item.effects.get(reference.effect) else { continue };
        let param = match reference.mask {
            Some(mask) => effect.masks.get(mask).and_then(|mask| mask.param(&reference.param)),
            None => effect.params.get(&reference.param),
        };
        let Some(keyframe) = param.and_then(|param| param.keyframes.iter().find(|key| key.time == reference.time)).cloned() else { continue };
        let occurrence = item.effects[..reference.effect].iter().filter(|candidate| candidate.effect == effect.effect).count();
        saved.push((
            timeline_time_of(item, reference.time),
            KeyframeClipboardEntry {
                effect: effect.effect.clone(),
                effect_occurrence: occurrence,
                param: reference.param.clone(),
                mask: reference.mask,
                offset: Tick::ZERO,
                keyframe,
            },
        ));
    }
    let Some(origin) = saved.iter().map(|(time, _)| *time).min() else { return false };
    app.ui.keyframe_clipboard = saved
        .into_iter()
        .map(|(time, mut entry)| {
            entry.offset = time - origin;
            entry
        })
        .collect();
    app.ui.status = format!("Copied {} keyframe{}", app.ui.keyframe_clipboard.len(), if app.ui.keyframe_clipboard.len() == 1 { "" } else { "s" });
    true
}

/// Paste only copied keyframes onto the selected clip at the playhead. Matching by effect id and
/// its occurrence makes text-layer keys land on the corresponding text layer, rather than on a
/// whole duplicated timeline clip.
pub(crate) fn paste_keyframes(app: &mut FilmcraftApp) -> Option<Result<Value, String>> {
    // Copy begins in Effect Controls, but the usual destination workflow is to click a different
    // graphic block in the Timeline and then paste. Keep the dedicated keyframe clipboard active
    // across that focus change so Ctrl/Cmd-V cannot fall through to clip duplication.
    if app.ui.keyframe_clipboard.is_empty() {
        return None;
    }
    let Some((clip, item, _)) = selected_clips(app).into_iter().next() else {
        return Some(Err("select the destination clip before pasting keyframes".into()));
    };
    let playhead = app.session.playhead();
    let mut keys = Vec::new();
    for entry in &app.ui.keyframe_clipboard {
        let effect = item.effects.iter().enumerate().filter(|(_, effect)| effect.effect == entry.effect).nth(entry.effect_occurrence).map(|(index, _)| index);
        let Some(effect) = effect else { return Some(Err(format!("the destination clip has no matching {} effect", entry.effect))) };
        let at = playhead + entry.offset;
        if at < item.start || at >= item.end() {
            return Some(Err("pasted keyframes must fit within the destination clip".into()));
        }
        let mut keyframe = entry.keyframe.clone();
        keyframe.time = item.moving_source_time_at(at);
        keys.push(json!({"effect": effect, "param": entry.param, "mask": entry.mask, "keyframe": keyframe}));
    }
    let result = app.session.execute("effects.pasteKeyframes", json!({"clip": clip.0, "keyframes": keys})).map_err(|error| error.to_string());
    match &result {
        Ok(value) => {
            if let Ok(selection) = serde_json::from_value(value["keyframes"].clone()) {
                app.ui.keyframe_selection = selection;
            }
            app.ui.status = format!("Pasted {} keyframe{}", app.ui.keyframe_selection.len(), if app.ui.keyframe_selection.len() == 1 { "" } else { "s" });
        }
        Err(error) => app.ui.status = error.clone(),
    }
    Some(result)
}

/// The selected clip (video first) and the audio linked to it when that audio is selected or
/// linked selection is on — so clip audio FX (Parametric EQ, Custom Setup) stay visible on A/V pairs.
pub(crate) fn selected_clips(app: &FilmcraftApp) -> Vec<(ClipId, TrackItem, TrackKind)> {
    let Some(seq) = app.session.active_sequence() else { return Vec::new() };
    let picked: Vec<(ClipId, &TrackItem, TrackKind)> = app
        .session
        .state
        .selection
        .iter()
        .filter_map(|c| {
            let (tid, it) = seq.find_item(*c)?;
            Some((*c, it, seq.track(tid)?.kind))
        })
        .collect();
    let Some(&(clip, it, kind)) = picked.iter().find(|p| p.2 == TrackKind::Video).or(picked.first()) else { return Vec::new() };
    let mut selected = it.clone();
    // Show the new controls on old gradients without rewriting the saved clip. The
    // first edit stores the parameter through effects.setParam or toggleAnimation.
    for e in &mut selected.effects {
        if e.effect == "vr_color_gradients"
            && let Some(def) = e.def()
        {
            for pd in &def.params {
                if !e.params.contains_key(pd.id) {
                    e.params.insert(pd.id.to_owned(), filmcraft_project::Param::new(pd.default.clone()));
                }
            }
        }
    }
    let mut out = vec![(clip, selected, kind)];
    if kind == TrackKind::Video {
        let linked = picked.iter().find(|p| p.2 == TrackKind::Audio && p.1.link.is_some() && p.1.link == it.link).copied().or_else(|| {
            if !app.session.state.linked_selection {
                return None;
            }
            let link = it.link?;
            seq.audio_tracks.iter().find_map(|t| t.items.iter().find(|i| i.link == Some(link)).map(|i| (i.id, i, TrackKind::Audio)))
        });
        if let Some((ac, ai, ak)) = linked {
            out.push((ac, ai.clone(), ak));
        }
    }
    out
}

/// An effect (or preset) dragged from the Effects panel and released over this panel is applied to
/// the clip shown here, so it need not be aimed at the clip in the Timeline (#2326). Transitions
/// need an edge, so they stay Timeline drops.
fn drop_effect(app: &mut FilmcraftApp, effect: &str, clips: &[(ClipId, TrackItem, TrackKind)]) {
    // the video clip first; its linked audio clip takes audio effects the video clip refuses
    let mut result = Err(filmcraft_engine::EngineError::NoSequence);
    for (clip, _, _) in clips {
        let params_clips = json!([clip.0]);
        result = if let Some(name) = effect.strip_prefix("preset:") {
            app.session.execute("presets.apply", json!({"preset": name, "clips": params_clips}))
        } else if let Some(name) = effect.strip_prefix(crate::drag::LUMETRI_PRESET_PREFIX) {
            app.session.execute("lumetri.applyPreset", json!({"name": name, "clips": params_clips}))
        } else {
            app.session.execute("effects.apply", json!({"effect": effect, "clips": params_clips}))
        };
        if result.is_ok() {
            break;
        }
    }
    if let Err(e) = result {
        app.ui.status = e.to_string();
    }
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let clips = selected_clips(app);
    let has_clip = !clips.is_empty();
    let shown = DropAction::<crate::drag::DragPayload>::new(move |payload| {
        let crate::drag::DragPayload::Effect(effect) = payload else { return false };
        has_clip
            && !filmcraft_project::find_effect(effect)
                .is_some_and(|d| matches!(d.kind, filmcraft_project::EffectKind::VideoTransition | filmcraft_project::EffectKind::AudioTransition))
    })
    .sizing(Sizing::Fill)
    .automation_key("effectControls.dropTarget")
    // The ruler, the lanes and the zoom bar each ease a zoom on their own clock, about times of their own: at Reduced
    // they take it at once, so they always show one time at one place.
    .show(ui, |ui, _| with_env(ui, |env| env.motion = Some(craft::behavior::MotionMode::Reduced), |ui| show_body(app, ui, rect, &clips)));
    if let Some(crate::drag::DragPayload::Effect(effect)) = shown.output.dropped {
        drop_effect(app, &effect, &clips);
    }
}

/// Warp Stabilizer's Stabilize row: the button (Stop while the analysis runs) and, when the flag is
/// on but the analysis no longer fits the clip, a note that it has to be pressed again.
fn stabilize_button(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, idx: usize, e: &filmcraft_project::EffectInstance) {
    use craft::ui::buttons::Button;
    use craft::ui::contract::{Props as _, Show as _};
    let running = filmcraft_engine::stabilizer::running(&app.session, clip, idx);
    let label = if running { tl!("Stop") } else { tl!("Stabilize") };
    if Button::new(label).automation_key(format!("effectControls.{}.stabilize", e.effect)).show(ui).clicked() {
        let cmd = if running { "effects.stopStabilize" } else { "effects.stabilize" };
        if let Err(err) = app.session.execute(cmd, json!({"clip": clip.0, "effect": idx})) {
            app.ui.status = err.to_string();
        }
    }
    // stabilizing is on but the analysis no longer fits the clip (trimmed, slipped, re-timed)
    if filmcraft_engine::stabilizer::needs_analysis(&app.session, clip, idx) {
        craft::ui::display::Text::new(tl!("Needs analysis")).role(craft::theme::TypeRole::Caption).show(ui);
    }
}

fn show_body(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, clips: &[(ClipId, TrackItem, TrackKind)]) {
    use craft::behavior::IconId;
    use craft::theme::ControlSize;
    use craft::timeline::ui::{
        Cell, ClipFill, ClipLane, Overlay, PropertyRowInfo, PropertyRows, RowKind, RulerLook, TimecodeField, TimelineRuler, TimelineView, TopStrip,
    };
    use craft::timeline::{FollowMode, TimeFormat, TimeRange, TimeView};
    use craft::ui::buttons::IconButton;
    use craft::ui::choice::Segmented;
    use craft::ui::contract::{Bind, Entry, Show as _};
    use craft::ui::layout_components::Stack;
    use craft::ui::runtime::env::Env;
    use craft::ui::sections::Panel;
    use craft::ui::style::{ScrollBarKind, StyleCx};
    use craft::ui::text::FieldLook;

    let clip_ids: Vec<_> = clips.iter().map(|(clip, _, _)| *clip).collect();
    keys::prune(app, &clip_ids);
    let Some((clip, it, _)) = clips.first() else {
        if let Some(id) = crate::panels::transition_controls::selected(app) {
            crate::panels::transition_controls::effect_controls(app, ui, id);
        } else {
            super::empty_state(tl!("(no clip selected)")).show(ui);
        }
        return;
    };
    let Some(seq) = app.session.active_sequence() else {
        super::empty_state(tl!("(no sequences)")).show(ui);
        return;
    };
    let format = TimeFormat::timecode(seq.settings.frame_rate.sane()).drop_frame(seq.settings.drop_frame).display(seq.settings.display);
    let track = seq.find_item(*clip).map(|(id, _)| id.0).unwrap_or_default();
    let start = it.start;
    let end = start + Tick(it.duration.0.max(1));
    let range = TimeRange::from_bounds(start, end);
    let list = list_width(if app.ui.effect_controls_split > 0.0 { app.ui.effect_controls_split } else { rect.width() * 0.58 }, rect.width());
    let playhead = app.session.playhead();
    let seq_name = seq_name(app);
    let info = [craft::timeline::model::ClipInfo {
        id: craft::timeline::model::ClipId(clip.0),
        track: craft::timeline::model::TrackId(track),
        range,
        name: &it.name,
        label: None,
        enabled: it.enabled,
        source: None,
        ..Default::default()
    }];
    let mut builds = Vec::new();
    for (clip, item, _) in clips {
        let mut build = rows::RowsBuild::default();
        rows::effect_rows(app, &mut build, *clip, item, effect_time_now(item, playhead));
        builds.push(build);
    }
    fn with_keys<'a>(row: &PropertyRowInfo<'static>, marks: &'a [craft::timeline::ui::KeyframeMark]) -> PropertyRowInfo<'a> {
        let row: PropertyRowInfo<'a> = row.clone();
        row.keys(marks)
    }
    let mut infos = Vec::new();
    let heading_key = |clip: ClipId, kind: TrackKind| rows::row_key(clip, &rows::RowContent::Heading(kind));
    for ((clip, _, kind), build) in clips.iter().zip(&builds) {
        let heading = if *kind == TrackKind::Video { tl!("Video") } else { tl!("Audio") };
        infos.push(PropertyRowInfo::new(heading_key(*clip, *kind), RowKind::Heading, heading));
        infos.extend(build.infos.iter().zip(&build.lanes).map(|(row, lane)| with_keys(row, &lane.marks)));
    }
    let refs: Vec<_> = builds.iter().flat_map(|b| &b.lanes).flat_map(|l| l.refs.iter().cloned()).collect();
    // A scrub with Shift held snaps to the keyframes the lanes draw, as a keyframe dragged with Shift does (#2441).
    let mut key_targets = craft::timeline::SnapTargets::new();
    for mark in builds.iter().flat_map(|b| &b.lanes).flat_map(|l| l.marks.iter()) {
        key_targets.push(mark.time);
    }
    let selection = keys::selection(app);
    let video_hint_row = clips
        .iter()
        .find(|(_, item, kind)| *kind == TrackKind::Video && item.graphic.as_deref().is_some_and(|graphic| graphic.has_responsive_time()))
        .map(|(clip, _, kind)| heading_key(*clip, *kind));
    let mut drag = app.ui.key_drag;
    // the body shows the keyframes, the footer their zoom bar
    #[derive(Clone, Copy)]
    struct Keyframes {
        area: zoom::KeyframeArea,
        /// The view the pass started with.
        shown: TimeView,
        view: TimeView,
        lanes: Rect,
        playhead: Tick,
    }
    let keyframes = std::cell::Cell::new(None);
    Panel::new(tl!("Effect Controls"))
        .collection_body()
        .footer(|ui, _| {
            // read-only: it reports no edit to apply; plain accent text at the start edge, as production's footer
            let row = Stack::new().fill_width().show(ui, |ui, _| {
                let _ = TimecodeField::new(tl!("Playhead"), Bind::given(playhead), format).look(FieldLook::Inline).large().read_only(true).show(ui);
            });
            // the keyframes' zoom bar, under their lanes and beside the timecode, where it takes no room from the rows
            let Some(Keyframes { area, shown, mut view, lanes, playhead }) = keyframes.get() else { return };
            if !lanes.is_finite() {
                return; // a pass that only measures has laid no lanes out
            }
            let height = StyleCx::of_env(ui.ctx(), &Env::of(ui)).scroll_bar_of(ScrollBarKind::Docked).thickness;
            let bar = Rect::from_x_y_ranges(lanes.x_range(), egui::Rangef::point(row.output.rect.center().y).expand(height / 2.0));
            TimelineView::new(tl!("Time"), Bind::bound(&mut view), format, end)
                .strip()
                .bar()
                .fit_origin(start)
                .follow(FollowMode::None, false, playhead)
                .bar_keys("effectControls.zoomBar", "effectControls.zoomBar.track")
                .show_at(ui, bar, |_, _| {});
            keyframes.set(Some(Keyframes { area, shown, view, lanes, playhead }));
        })
        .show_at(ui, rect, |ui, _| {
            let area = zoom::KeyframeArea::new(*clip, range, ui.available_width() - list);
            let shown = area.view(app);
            let mut view = shown;
            let lane_playhead = area.playhead(playhead);
            // the playhead's line crosses the ruler and the clip bar, as it runs on down the lanes
            let overlay = Overlay::default();
            let strip = TimelineView::new(tl!("Effect Controls"), Bind::bound(&mut view), format, end)
                .strip()
                .fit_origin(start)
                .follow(FollowMode::None, false, lane_playhead)
                .header_extent(list)
                .overlay(&overlay);
            strip.show(ui, |ui, _| {
                let rtl = ui.layout().prefer_right_to_left();
                let top = TopStrip::new(list).show(ui, |ui, _| {
                    Stack::new().fill_width().show(ui, |ui, _| {
                        let entries = [
                            Entry::new(false, tlf!("Source · {name}", name = it.name).to_string()).enabled(false),
                            Entry::new(true, format!("{seq_name} · {}", it.name)),
                        ];
                        // one line across the list column, the two halves cut, as production's pair of pills
                        Segmented::new(tl!("Source and sequence"), Bind::given(true), &entries).sizing(Sizing::FillWidth).show(ui);
                    });
                    Stack::new().fill_width().show(ui, |ui, _| {
                        // production's lane header: a short ruler and a thin clip bar over the lanes
                        let mut ruler =
                            TimelineRuler::new(tl!("Time ruler"), Bind::given(playhead)).look(RulerLook::Lane).automation_key("effectControls.ruler");
                        if ui.input(|i| i.modifiers.shift) {
                            ruler = ruler.snap(&key_targets);
                        }
                        let ruler = ruler.show(ui);
                        for event in &ruler.playhead.events {
                            if let Some(time) = event.value() {
                                // A ruler click picks the destination for a keyframe paste. It is also a press in
                                // this panel, so Ctrl/Cmd-V must not fall through to the Timeline clipboard.
                                app.ui.focused = crate::dock::PanelKind::EffectControls;
                                app.stop_for_scrub();
                                // A held ruler scrub keeps sending positions after the pointer leaves the lane.
                                // Effect Controls represents this clip only, so its playhead stops at the clip's
                                // edges instead of wandering into sequence time where the selected item does not
                                // exist.
                                app.session.set_playhead((*time).clamp(start, end));
                            }
                        }
                        ClipLane::new(&info).tool(None).fill(ClipFill::Neutral).size(ControlSize::Sm).show(ui);
                    });
                });
                // the lanes' side of the strip: the headers stand along the start edge
                let mut lanes = top.output.rect;
                if rtl {
                    lanes.max.x -= list;
                } else {
                    lanes.min.x += list;
                }
                overlay.panes(lanes, lanes.left());
            });
            // A keyframe drag is measured in points, so the lanes keep still under a press: a scroll at their edge or a
            // zoom would leave the keyframe behind the pointer.
            let still = ui.input(|i| i.pointer.any_down());
            let lanes_view = if still { Bind::given(view) } else { Bind::bound(&mut view) };
            // The header strip above and the PropertyRows body occupy distinct surfaces. The
            // latter is the actual one containing the blue playhead and keyframe diamonds.
            let mut property_lanes_rect = ui.available_rect_before_wrap();
            if ui.layout().prefer_right_to_left() {
                property_lanes_rect.max.x -= list;
            } else {
                property_lanes_rect.min.x += list;
            }
            let mut graph_pointer_event = false;
            let output = PropertyRows::new(tl!("Effect properties"), &infos, &selection, Bind::bound(&mut drag), lanes_view, format, end)
                .playhead(lane_playhead)
                .list_width(list)
                .divider_key("effectControls.divider")
                .show(ui, |ui, key, cell| {
                    if video_hint_row.as_ref() == Some(&key) && matches!(cell, Cell::Content) {
                        let hint = tl!("Responsive Design – Time remaps the graphic's layer keyframes; clip effects like Opacity and Motion keep media time");
                        IconButton::new(IconId::new("info")).label(hint).tooltip(hint).automation_key("effectControls.graphicTimeHint").show(ui);
                        return;
                    }
                    for ((clip, item, _), build) in clips.iter().zip(&builds) {
                        let Some(index) = build.infos.iter().position(|row| row.key == key) else { continue };
                        let Some(content) = build.content.get(index) else { continue };
                        match content {
                            rows::RowContent::CustomSetup { effect } if matches!(cell, Cell::Content) => {
                                if let Some(e) = item.effects.get(*effect) {
                                    rows::custom_setup_row(app, ui, *clip, *effect, &e.effect);
                                }
                            }
                            rows::RowContent::MaskTools { .. } | rows::RowContent::MaskInverted { .. } if matches!(cell, Cell::Content) => {
                                crate::panels::masks::mask_cell(app, ui, *clip, content);
                            }
                            rows::RowContent::MaskGroup { .. } if matches!(cell, Cell::Trailing) => {
                                crate::panels::masks::mask_cell(app, ui, *clip, content);
                            }
                            rows::RowContent::Param { effect, mask, param } | rows::RowContent::Detail { effect, mask, param, .. } => {
                                let Some(e) = item.effects.get(*effect) else { continue };
                                let pd = if mask.is_some() {
                                    filmcraft_project::mask::mask_param_defs().iter().find(|p| p.id == *param)
                                } else {
                                    e.def().and_then(|d| d.param(param))
                                };
                                let Some(pd) = pd else { continue };
                                let p = match mask {
                                    Some(m) => e.masks.get(*m).and_then(|m| m.param(param)),
                                    None => e.params.get(*param),
                                };
                                if let (rows::RowContent::Param { .. }, Cell::Value, Some(p)) = (content, cell, p) {
                                    if mask.is_none() && e.effect == "warp_stabilizer" && pd.id == "stabilize" {
                                        stabilize_button(app, ui, *clip, *effect, e);
                                    } else {
                                        let value = p.value_at(effect_time_now(item, playhead));
                                        values::show(app, ui, &values::ParamTarget::Effect { clip: *clip, idx: *effect, mask: *mask }, pd, &value);
                                    }
                                } else if let rows::RowContent::Detail { speed, .. } = content {
                                    let at = ParamAt { clip: *clip, it: item, idx: *effect, e, mask: *mask, pd };
                                    graph_pointer_event |= graphs::show(app, ui, cell, at, *speed);
                                }
                            }
                            _ => {}
                        }
                        break;
                    }
                });
            let key_selection_event = output.keys.select.as_ref().is_some_and(|change| !matches!(change, craft::behavior::SelectionChange::Clear));
            let key_pointer_event = output.keys.delta.is_some()
                || key_selection_event
                || output.keys.clicked.is_some()
                || output.keys.double_clicked.is_some()
                || output.keys.context.is_some();
            // The blue playhead crosses the lanes visually, so it must be draggable there as well
            // as in the ruler. Keep this as raw pointer state rather than a lane-wide widget: the
            // property rows still own their keyframe diamonds, marquee, and scrolling.
            let playhead_drag_id = ui.scope_id().with("effectControls.playheadDrag");
            let mut dragging_playhead = ui.data(|data| data.get_temp::<bool>(playhead_drag_id)).unwrap_or(false);
            let began_on_playhead = !dragging_playhead
                && !key_pointer_event
                && !graph_pointer_event
                && ui.input(|input| {
                    input.pointer.primary_down()
                        && input.pointer.press_origin().is_some_and(|origin| {
                            property_lanes_rect.contains(origin)
                                && (origin.x - view.x_of(playhead, property_lanes_rect.left())).abs() <= 6.0
                                && input.pointer.interact_pos().is_some_and(|pointer| pointer.distance_sq(origin) > 4.0)
                        })
                });
            if began_on_playhead {
                ui.data_mut(|data| data.insert_temp(playhead_drag_id, true));
                dragging_playhead = true;
            }
            if dragging_playhead {
                if let Some(pointer) = ui.input(|input| input.pointer.primary_down().then(|| input.pointer.interact_pos()).flatten()) {
                    app.ui.focused = crate::dock::PanelKind::EffectControls;
                    app.stop_for_scrub();
                    app.session.set_playhead(view.time_at(pointer.x, property_lanes_rect.left()).clamp(start, end));
                }
                if ui.input(|input| input.pointer.primary_released()) {
                    ui.data_mut(|data| data.remove_temp::<bool>(playhead_drag_id));
                }
            }

            // The empty part of a keyframe lane is the natural paste target: after selecting a
            // different Graphic in the Timeline, a single click here chooses the destination
            // time for Ctrl/Cmd-V. Read the completed click from the input stream instead of
            // registering another interactive widget over the lanes: TimelineView owns the
            // blue playhead and keyframe drags, and an overlay would steal those gestures.
            let lane_paste_target =
                ui.input(|input| input.pointer.button_clicked(egui::PointerButton::Primary).then(|| input.pointer.interact_pos()).flatten());
            if let Some(pointer) = lane_paste_target.filter(|pointer| !key_pointer_event && !graph_pointer_event && property_lanes_rect.contains(*pointer)) {
                app.ui.focused = crate::dock::PanelKind::EffectControls;
                app.stop_for_scrub();
                let time = view.time_at(pointer.x, property_lanes_rect.left()).clamp(start, end);
                app.session.set_playhead(time);
            }
            keyframes.set(Some(Keyframes { area, shown, view, lanes: property_lanes_rect, playhead: lane_playhead }));
            if let Some(width) = output.list_width.as_ref().and_then(|event| event.value()) {
                app.ui.effect_controls_split = list_width(*width, rect.width());
            }
            if output.keys.select.is_some() || output.keys.clicked.is_some() || output.keys.double_clicked.is_some() || output.keys.context.is_some() {
                // Selecting a diamond is a press in Effect Controls even when its row itself did not receive a row
                // event. That makes the next Ctrl/Cmd-C use the keyframe clipboard rather than the Timeline's clip
                // clipboard.
                app.ui.focused = crate::dock::PanelKind::EffectControls;
            }
            for ((clip, item, _), build) in clips.iter().zip(&builds) {
                rows::handle_events(app, ui, *clip, item, &output, build);
            }
            // Alt held for the drag: Premiere copies the keys instead of moving them. The
            // framework previews the drop as a move; the commit keeps the originals and the
            // copies become the selection. The Copy cursor names the drop while it runs.
            let copy = ui.input(|i| i.modifiers.alt);
            if copy && output.keys.delta.is_some() && !app.ui.keyframe_selection.is_empty() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Copy);
            }
            keys::apply(app, &output.keys, &refs, copy);
            if let Some((id, opener)) = output.context_opener.as_ref()
                && let Some(reference) = refs.iter().find(|r| keys::key_id(r) == *id)
                && let Some((_, item, _)) = clips.iter().find(|(clip, _, _)| clip.0 == reference.clip)
                && let Some(effect) = item.effects.get(reference.effect)
            {
                let param = match reference.mask {
                    Some(m) => effect.masks.get(m).and_then(|m| m.param(&reference.param)),
                    None => effect.params.get(&reference.param),
                };
                if let Some(key) = param.and_then(|p| p.keyframes.iter().find(|k| k.time == reference.time)) {
                    keys::key_menu(app, ui, opener, reference, key.interp);
                }
            }
        });
    app.ui.key_drag = drag;
    if let Some(Keyframes { area, shown, view, .. }) = keyframes.get() {
        area.keep(app, shown, view);
    }
}

fn seq_name(app: &FilmcraftApp) -> String {
    app.session.state.active_sequence.and_then(|s| app.session.project.item(s)).map(|i| i.name.clone()).unwrap_or_default()
}

pub(super) fn param_text(project: &filmcraft_project::Project, id: &str, value: &ParamValue) -> String {
    match value {
        ParamValue::Text(s) if id.ends_with("_lut") => filmcraft_render::luts::label(Some(project), s),
        ParamValue::Text(s) if s.is_empty() => tl!("None").into(),
        ParamValue::Text(s) => s.clone(),
        ParamValue::Curve(pts) if pts.is_empty() || *pts == [[0.0, 0.0], [1.0, 1.0]] => tl!("Default").into(),
        ParamValue::Curve(pts) => tlf!("Custom ({n} points)", n = pts.len()),
        other => format!("{other:?}"),
    }
}

/// A kittest harness `size` big over `app` that runs `show` with the headless runtime installed before `show` first
/// runs. The harness runs a frame as it is built, before its context can be installed on, so that frame shows nothing:
/// a panel shown there would publish its command states to a board that has no command sets.
#[cfg(test)]
fn ui_harness(
    size: egui::Vec2,
    app: FilmcraftApp,
    mut show: impl FnMut(&mut egui::Ui, &mut FilmcraftApp) + 'static,
) -> egui_kittest::Harness<'static, FilmcraftApp> {
    let installed = std::rc::Rc::new(std::cell::Cell::new(false));
    let shows = installed.clone();
    let harness = egui_kittest::Harness::builder().with_size(size).build_ui_state(
        move |ui, app: &mut FilmcraftApp| {
            if shows.get() {
                show(ui, app);
            }
        },
        app,
    );
    crate::framework::install_headless(&harness.ctx);
    installed.set(true);
    harness
}

#[cfg(test)]
mod lane_tests {
    use super::*;

    #[test]
    fn pastes_keyframes_onto_a_different_graphic_selected_in_the_timeline() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let source = ClipId(session.execute("graphics.newText", json!({"text": "One", "time": 0, "seconds": 1})).unwrap()["clip"].as_u64().unwrap());
        session.execute("graphics.set", json!({"clip": source.0, "layer": 0, "keyframe": true, "time": 0, "props": {"position": [200, 300]}})).unwrap();
        let destination = ClipId(
            session
                .execute(
                    "graphics.newText",
                    json!({"text": "Three", "time": Tick::from_seconds_f64(3.0).0, "seconds": 1, "newClip": true}),
                )
                .unwrap()["clip"]
                .as_u64()
                .unwrap(),
        );
        let source_effect =
            session.active_sequence().unwrap().find_item(source).unwrap().1.effects.iter().position(|effect| effect.effect == "graphic_text").unwrap();
        session.execute("timeline.select", json!({"clips": [source.0]})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.focused = crate::dock::PanelKind::EffectControls;
        app.ui.keyframe_selection = vec![KeyframeRef { clip: source.0, effect: source_effect, param: "position".into(), mask: None, time: Tick::ZERO }];
        assert!(copy_keyframes(&mut app));

        // This is the ordinary editing flow: select Graphic 3 on the Timeline, then paste the
        // keyframes copied from Graphic 1. Focus is deliberately no longer Effect Controls.
        let destination_start = app.session.active_sequence().unwrap().find_item(destination).unwrap().1.start;
        app.session.execute("timeline.select", json!({"clips": [destination.0]})).unwrap();
        app.session.execute("playhead.set", json!({"time": destination_start.0})).unwrap();
        app.ui.focused = crate::dock::PanelKind::Timeline;
        paste_keyframes(&mut app).expect("the dedicated clipboard handles paste").unwrap();

        let (_, item) = app.session.active_sequence().unwrap().find_item(destination).unwrap();
        let effect = item.effects.iter().find(|effect| effect.effect == "graphic_text").unwrap();
        assert!(effect.params["position"].keyframes.iter().any(|key| key.time == item.moving_source_time_at(destination_start)));
    }

    #[test]
    fn keyframe_clipboard_rejects_non_graphic_audio_keys() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let audio = session.active_sequence().unwrap().audio_tracks[0].items[0].id;
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.focused = crate::dock::PanelKind::EffectControls;
        app.ui.keyframe_selection = vec![KeyframeRef { clip: audio.0, effect: 0, param: "gain".into(), mask: None, time: Tick::ZERO }];

        assert!(copy_keyframes(&mut app), "Effect Controls consumes the unsupported copy command");
        assert!(app.ui.keyframe_clipboard.is_empty());
        assert!(app.ui.status.contains("Graphic clips only"));
    }

    /// A damaged clip still draws the ruler and the Properties panel.
    #[test]
    fn a_clip_without_a_duration_still_draws() {
        use egui_kittest::kittest::Queryable as _;

        // the headless fonts cover English only; another test may have left another language on
        let _english = crate::i18n::English::hold();
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let clip = session.active_sequence().unwrap().video_tracks[0].items[0].id;
        session.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        session.execute("effects.toggleAnimation", json!({"clip": clip.0, "effect": "motion", "param": "scale"})).unwrap();
        let seq = session.state.active_sequence.unwrap();
        let app = FilmcraftApp::new(session, &egui::Context::default());
        let mut harness = ui_harness(vec2(1400.0, 500.0), app, |ui, app| {
            let rect = ui.available_rect_before_wrap();
            let (left, right) = rect.split_left_right_at_x(rect.center().x);
            show(app, ui, left);
            properties_panel(app, ui, right);
        });
        for duration in [0, -5 * filmcraft_time::TICKS_PER_SECOND] {
            let project = std::sync::Arc::make_mut(&mut harness.state_mut().session.project);
            project.sequence_mut(seq).unwrap().find_item_mut(clip).unwrap().1.duration = Tick(duration);
            let ctx = harness.ctx.clone();
            crate::framework::before_input(&ctx, harness.state_mut());
            ctx.request_repaint();
            harness.step();
            assert!(harness.query_by(|node| node.author_id() == Some("effectControls.ruler")).is_some());
        }
    }
}

#[cfg(test)]
mod graph_drag_tests {
    use super::*;
    use craft::timeline::ui::{Cell, TimelineView};
    use craft::timeline::{TimeFormat, TimeRange, TimeView};
    use craft::ui::contract::Bind;
    use egui_kittest::kittest::Queryable as _;
    use filmcraft_geom::Vec2;
    use filmcraft_project::{Interpolation, Keyframe, Param};

    /// Dragging one curve of a point keyframe changes that coordinate only (#239).
    #[test]
    fn position_graph_drags_one_coordinate_of_a_point_keyframe() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let seq = session.state.active_sequence.unwrap();
        let clip = session.active_sequence().unwrap().video_tracks[0].items[0].id;
        let item = std::sync::Arc::make_mut(&mut session.project).sequence_mut(seq).unwrap().find_item_mut(clip).unwrap().1;
        let mut first = Keyframe::new(item.source_in + Tick(item.duration.0 / 4), ParamValue::Vec2(Vec2::new(400.0, 300.0)));
        let mut second = Keyframe::new(item.source_in + Tick(item.duration.0 * 3 / 4), ParamValue::Vec2(Vec2::new(800.0, 500.0)));
        first.interp = Interpolation::Bezier;
        second.interp = Interpolation::Bezier;
        let index = item.effects.iter().position(|effect| effect.effect == "motion").unwrap();
        item.effects[index].params.insert("position".into(), Param { value: first.value.clone(), keyframes: vec![first.clone(), second.clone()] });
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.keyframe_selection = vec![KeyframeRef { clip: clip.0, effect: index, param: "position".into(), mask: None, time: first.time }];
        let mut harness = ui_harness(vec2(800.0, 300.0), app, move |ui, app| {
            let item = app.session.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
            let effect = &item.effects[index];
            let definition = effect.def().unwrap().param("position").unwrap();
            let format = TimeFormat::timecode(app.session.sequence_rate());
            let range = TimeRange::new(item.start, Tick(item.duration.0.max(1)));
            let view = TimeView::fit(range, ui.available_width(), 0.0);
            TimelineView::new("Graph", Bind::given(view), format, range.end()).show(ui, |ui, _| {
                let at = ParamAt { clip, it: &item, idx: index, e: effect, mask: None, pd: definition };
                graphs::show(app, ui, Cell::DetailLane, at, false);
            });
        });
        let ctx = harness.ctx.clone();
        crate::framework::before_input(&ctx, harness.state_mut());
        ctx.request_repaint();
        harness.step();
        let key = format!("effectControls.position.graph.keyframe.{}.y", first.time.0);
        let start = harness.query_by(|node| node.author_id() == Some(key.as_str())).expect("Y curve key").rect().center();
        let end = start - vec2(0.0, 20.0);
        for event in [
            egui::Event::PointerMoved(start),
            egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() },
            egui::Event::PointerMoved(end),
            egui::Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() },
        ] {
            harness.input_mut().events.push(event);
            let ctx = harness.ctx.clone();
            crate::framework::before_input(&ctx, harness.state_mut());
            ctx.request_repaint();
            harness.step();
        }
        let item = harness.state().session.active_sequence().unwrap().find_item(clip).unwrap().1;
        let after = &item.effects[index].params["position"].keyframes;
        let old = first.value.as_vec2().unwrap();
        let new = after[0].value.as_vec2().unwrap();
        assert_eq!(old.x, new.x);
        assert_ne!(old.y, new.y);
        assert_eq!(after[1], second);
    }

    /// A double-click on the empty value graph keys the parameter there; a scalar takes the pointer's value.
    #[test]
    fn a_double_click_on_the_value_graph_adds_a_keyframe() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let seq = session.state.active_sequence.unwrap();
        let clip = session.active_sequence().unwrap().video_tracks[0].items[0].id;
        let item = std::sync::Arc::make_mut(&mut session.project).sequence_mut(seq).unwrap().find_item_mut(clip).unwrap().1;
        let first = Keyframe::new(item.source_in + Tick(item.duration.0 / 4), ParamValue::Float(20.0));
        let second = Keyframe::new(item.source_in + Tick(item.duration.0 * 3 / 4), ParamValue::Float(80.0));
        let index = item.effects.iter().position(|effect| effect.effect == "motion").unwrap();
        item.effects[index].params.insert("rotation".into(), Param { value: first.value.clone(), keyframes: vec![first, second] });
        let app = FilmcraftApp::new(session, &egui::Context::default());
        let mut harness = ui_harness(vec2(800.0, 300.0), app, move |ui, app| {
            let item = app.session.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
            let effect = &item.effects[index];
            let definition = effect.def().unwrap().param("rotation").unwrap();
            let format = TimeFormat::timecode(app.session.sequence_rate());
            let range = TimeRange::new(item.start, Tick(item.duration.0.max(1)));
            let view = TimeView::fit(range, ui.available_width(), 0.0);
            TimelineView::new("Graph", Bind::given(view), format, range.end()).show(ui, |ui, _| {
                let at = ParamAt { clip, it: &item, idx: index, e: effect, mask: None, pd: definition };
                graphs::show(app, ui, Cell::DetailLane, at, false);
            });
        });
        let ctx = harness.ctx.clone();
        crate::framework::before_input(&ctx, harness.state_mut());
        ctx.request_repaint();
        harness.step();
        let plot = harness.query_by(|node| node.author_id() == Some("effectControls.rotation.graph")).expect("the graph").rect();
        // near the clip's start, away from both keys
        let at = egui::pos2(plot.left() + plot.width() * 0.08, plot.center().y);
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        // a click a pass, the passes inside the double-click delay
        for events in [vec![egui::Event::PointerMoved(at)], vec![press(true), press(false)], vec![press(true), press(false)], Vec::new()] {
            harness.input_mut().events.extend(events);
            let ctx = harness.ctx.clone();
            crate::framework::before_input(&ctx, harness.state_mut());
            ctx.request_repaint();
            harness.step();
        }
        let item = harness.state().session.active_sequence().unwrap().find_item(clip).unwrap().1;
        let keys = &item.effects[index].params["rotation"].keyframes;
        assert_eq!(keys.len(), 3, "the double-click added a keyframe: {keys:?}");
        assert!(keys[0].time < item.source_in + Tick(item.duration.0 / 4), "before the first key, where it was clicked");
    }
}

#[cfg(test)]
mod frame_hold_tests {
    //! #1675: on a Frame Hold clip with Hold Filters off the effects keep animating through the
    //! hold, so the panels that show effect values read them where the render does, as Effect
    //! Controls does, and not on the held frame.
    use super::*;
    use crate::panels::audio_fx_editor::FxTarget;
    use filmcraft_geom::Vec2;
    use filmcraft_project::{Keyframe, Param};

    #[derive(Clone, Copy, Debug)]
    enum Panel {
        Lumetri,
        Masks,
        TransformHandles,
        AudioFxEditor,
    }

    fn animate(it: &mut TrackItem, effect: &str, param: &str, from: ParamValue, to: ParamValue) {
        let (a, b) = (it.moving_source_time_at(it.start), it.moving_source_time_at(it.end() - Tick(1)));
        let e = it.effects.iter_mut().find(|e| e.effect == effect).unwrap();
        e.params.insert(param.into(), Param { value: from.clone(), keyframes: vec![Keyframe::new(a, from), Keyframe::new(b, to)] });
    }

    /// A V1 clip and an A1 clip under the playhead, their effects animated from
    /// their In to their Out, each held on its In (`Some(hold_filters)`) or not held.
    fn app(hold: Option<bool>) -> FilmcraftApp {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let v = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
        // away from the In, where the held and the moving times meet
        let ph = v.start + Tick(v.duration.0 / 2);
        s.execute("playhead.set", json!({"time": ph.0})).unwrap();
        let a = s.active_sequence().unwrap().audio_tracks.iter().find_map(|t| t.item_at(ph)).unwrap().id;
        s.execute("effects.apply", json!({"clips": [v.id.0], "effect": "lumetri"})).unwrap();
        s.execute("effects.apply", json!({"clips": [a.0], "effect": "parametric_eq"})).unwrap();
        s.execute("timeline.select", json!({"clips": [v.id.0]})).unwrap();
        s.execute("masks.add", json!({"clip": v.id.0, "effect": "opacity", "shape": "ellipse"})).unwrap();
        s.execute("effects.select", json!({"clip": v.id.0, "effect": "motion"})).unwrap();
        if let Some(hold_filters) = hold {
            s.execute("clip.frameHoldOptions", json!({"clips": [v.id.0], "holdOn": "in", "holdFilters": hold_filters})).unwrap();
        }
        let seq = s.state.active_sequence.unwrap();
        let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap();
        let it = q.find_item_mut(v.id).unwrap().1;
        animate(it, "motion", "position", ParamValue::Vec2(Vec2::new(400.0, 300.0)), ParamValue::Vec2(Vec2::new(800.0, 500.0)));
        animate(it, "lumetri", "saturation", ParamValue::Float(50.0), ParamValue::Float(150.0));
        let it = q.find_item_mut(a).unwrap().1;
        animate(it, "parametric_eq", "b1_gain", ParamValue::Float(-12.0), ParamValue::Float(12.0));
        // Frame Hold Options takes video clips; an imported edit list can hold an audio clip
        if let Some(hold_filters) = hold {
            (it.frame_hold, it.hold_filters) = (Some(it.source_in), hold_filters);
        }
        FilmcraftApp::new(s, &egui::Context::default())
    }

    /// Reads the values exposed by each panel at its actual display time.
    fn observe(mut app: FilmcraftApp, panel: Panel) -> String {
        use craft::behavior::{CanvasView, kurbo::Point};
        use craft::ui::canvas::Canvas;
        use craft::ui::contract::ShowContainer as _;

        let seq = app.session.active_sequence().unwrap();
        let frame = (seq.settings.width, seq.settings.height);
        if let Panel::TransformHandles = panel {
            return format!("{:?}", crate::panels::transform_handles::selected_placement(&app, frame).unwrap().2);
        }
        let audio_target = if let Panel::AudioFxEditor = panel {
            let it = seq.audio_tracks.iter().find_map(|t| t.item_at(app.session.playhead())).unwrap();
            Some(FxTarget::Clip { clip: it.id.0, index: it.effects.iter().position(|e| e.effect == "parametric_eq").unwrap() })
        } else {
            None
        };
        if let Panel::Masks = panel {
            let clip = app.session.state.selection[0];
            app.session.execute("masks.select", json!({"clip": clip.0, "effect": "opacity", "mask": 0})).unwrap();
        }
        let mut harness = ui_harness(vec2(1200.0, 900.0), app, move |ui, app| match panel {
            Panel::Lumetri => {
                let rect = ui.available_rect_before_wrap();
                crate::panels::lumetri::show(app, ui, rect);
            }
            Panel::Masks => {
                let rect = ui.available_rect_before_wrap();
                let centre = Point::new(f64::from(frame.0) / 2.0, f64::from(frame.1) / 2.0);
                let view = CanvasView::new(rect, centre, 0.4);
                Canvas::new("Program").view(view).show_at(ui, rect, |ui, _| crate::panels::masks::canvas_controls(app, ui));
            }
            Panel::AudioFxEditor => {
                crate::panels::audio_fx_editor::sync(app, ui.ctx());
                crate::panels::dialogs::host(ui.ctx()).with(|host| host.run(ui));
                crate::panels::audio_fx_editor::poll(app, ui.ctx());
            }
            Panel::TransformHandles => {}
        });
        if let Some(target) = audio_target {
            let ctx = harness.ctx.clone();
            crate::panels::audio_fx_editor::open(harness.state_mut(), &ctx, target);
        }
        for _ in 0..3 {
            let ctx = harness.ctx.clone();
            crate::framework::before_input(&ctx, harness.state_mut());
            ctx.request_repaint();
            harness.step();
        }
        match panel {
            Panel::Lumetri => keyed_value(&harness, "lumetri.param.saturation"),
            Panel::Masks => keyed_value(&harness, "program.mask.vertex.0"),
            Panel::AudioFxEditor => keyed_value(&harness, "fxEditor.parametric_eq.node.b1"),
            Panel::TransformHandles => unreachable!("handled before building the harness"),
        }
    }

    /// The value of the node with automation id `key`.
    fn keyed_value(harness: &egui_kittest::Harness<'_, FilmcraftApp>, key: &str) -> String {
        use egui_kittest::kittest::Queryable as _;
        harness.query_by(|node| node.author_id() == Some(key)).and_then(|node| node.value()).unwrap_or_else(|| panic!("{key} has a value"))
    }

    #[test]
    fn panels_show_effect_values_where_the_render_takes_them_on_a_frame_hold() {
        let _english = crate::i18n::English::hold();
        for panel in [Panel::Lumetri, Panel::Masks, Panel::TransformHandles, Panel::AudioFxEditor] {
            let moving = observe(app(None), panel);
            let held = observe(app(Some(true)), panel);
            assert!(moving != held, "{panel:?}: with Hold Filters on it shows the held frame's values");
            assert!(observe(app(Some(false)), panel) == moving, "{panel:?}: with Hold Filters off it shows the values it shows without the hold");
        }
    }
}

#[cfg(test)]
mod uniform_scale_tests {
    //! #4381: with Uniform Scale on, Scale Width does nothing (Motion and Transform scale both
    //! axes by Scale / Scale Height), so its row is greyed out and its value can't be changed.
    use super::*;

    /// Scale Width keyframes selected while Uniform Scale was off (Select All) leave the selection
    /// once it's on: dragging a selected Scale keyframe doesn't move them, and Select All skips them.
    #[test]
    fn scale_width_keyframes_leave_the_selection_while_uniform_scale_is_on() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let clip = session.active_sequence().unwrap().video_tracks[0].items[0].id;
        for param in ["scale", "scale_width"] {
            session.execute("effects.addKeyframe", json!({"clip": clip.0, "effect": "motion", "param": param})).unwrap();
        }
        session.execute("effects.setParam", json!({"clip": clip.0, "effect": "motion", "param": "uniform_scale", "value": false})).unwrap();
        session.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.focused = crate::dock::PanelKind::EffectControls;
        assert!(select_all_keyframes(&mut app));
        assert!(app.ui.keyframe_selection.iter().any(|k| k.param == "scale_width"));
        app.session.execute("effects.setParam", json!({"clip": clip.0, "effect": "motion", "param": "uniform_scale", "value": true})).unwrap();
        keys::prune(&mut app, &[clip]);
        assert!(app.ui.keyframe_selection.iter().any(|k| k.param == "scale"));
        assert!(app.ui.keyframe_selection.iter().all(|k| k.param != "scale_width"));
        assert!(select_all_keyframes(&mut app));
        assert!(app.ui.keyframe_selection.iter().all(|k| k.param != "scale_width"), "with Uniform Scale on, Select All skips Scale Width's keyframes");
    }

    /// Uniform Scale turned on during a group drag: the drop moves the Scale keyframes, not Scale
    /// Width's, which were in the drag when it began.
    #[test]
    fn scale_width_keyframes_leave_a_drag_when_uniform_scale_turns_on_during_it() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let it = &session.active_sequence().unwrap().video_tracks[0].items[0];
        let (clip, time) = (it.id, it.start + Tick(it.duration.0 / 2));
        for param in ["scale", "scale_width"] {
            session.execute("effects.addKeyframe", json!({"clip": clip.0, "effect": "motion", "param": param, "time": time.0})).unwrap();
        }
        session.execute("effects.setParam", json!({"clip": clip.0, "effect": "motion", "param": "uniform_scale", "value": false})).unwrap();
        session.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.focused = crate::dock::PanelKind::EffectControls;
        assert!(select_all_keyframes(&mut app));
        let refs = app.ui.keyframe_selection.clone();
        let times = |app: &FilmcraftApp, param: &str| {
            let it = app.session.active_sequence().unwrap().find_item(clip).unwrap().1;
            let effect = it.effects.iter().find(|e| e.effect == "motion").unwrap();
            effect.params[param].keyframes.iter().map(|k| k.time).collect::<Vec<_>>()
        };
        let (scale, width) = (times(&app, "scale"), times(&app, "scale_width"));
        app.session.execute("effects.setParam", json!({"clip": clip.0, "effect": "motion", "param": "uniform_scale", "value": true})).unwrap();
        let mut events = craft::timeline::ui::KeyEvents::default();
        events.delta = Some(craft::behavior::EditEvent::commit(
            craft::behavior::GestureId::new(1),
            craft::behavior::Mixed::Same(Tick::ZERO),
            app.session.sequence_rate().frame_duration(),
        ));
        keys::apply(&mut app, &events, &refs, false);
        assert_ne!(times(&app, "scale"), scale);
        assert_eq!(times(&app, "scale_width"), width);
    }

    #[test]
    fn deleting_selected_keys_skips_rows_that_became_disabled() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let clip = session.active_sequence().unwrap().video_tracks[0].items[0].id;
        for param in ["scale", "scale_width"] {
            session.execute("effects.addKeyframe", json!({"clip": clip.0, "effect": "motion", "param": param})).unwrap();
        }
        session.execute("effects.setParam", json!({"clip": clip.0, "effect": "motion", "param": "uniform_scale", "value": false})).unwrap();
        session.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.focused = crate::dock::PanelKind::EffectControls;
        assert!(select_all_keyframes(&mut app));
        let refs = app.ui.keyframe_selection.clone();
        app.session.execute("effects.setParam", json!({"clip": clip.0, "effect": "motion", "param": "uniform_scale", "value": true})).unwrap();
        let times = |app: &FilmcraftApp, param: &str| {
            let it = app.session.active_sequence().unwrap().find_item(clip).unwrap().1;
            it.effect("motion").unwrap().params[param].keyframes.iter().map(|key| key.time).collect::<Vec<_>>()
        };
        let (scale, width) = (times(&app, "scale"), times(&app, "scale_width"));
        let mut events = craft::timeline::ui::KeyEvents::default();
        events.delete = true;
        keys::apply(&mut app, &events, &refs, false);
        assert!(times(&app, "scale").is_empty());
        assert_eq!(times(&app, "scale_width"), width);
        assert!(app.ui.keyframe_selection.is_empty());
        app.session.undo();
        assert_eq!(times(&app, "scale"), scale);
    }

    /// Whether the render ignores the Scale Width of effect `idx` of `it` at media time `mt`: the
    /// result is the same with Scale Width at 50 % as at 200 %. Motion through
    /// `filmcraft_render::motion_matrix`, graphic layers through `item_layer_specs`.
    fn render_ignores_scale_width(seq: &filmcraft_project::Sequence, it: &TrackItem, idx: usize, mt: Tick) -> bool {
        let with = |width: f64| {
            let mut it = it.clone();
            let p = it.effects[idx].params.get_mut("scale_width").unwrap();
            (p.value, p.keyframes) = (ParamValue::Float(width), Vec::new());
            if it.effects[idx].effect == "motion" {
                format!("{:?}", filmcraft_render::motion_matrix(seq, &it, (1920, 1080), None, mt))
            } else {
                let specs = filmcraft_render::graphic_clip::item_layer_specs(&it, mt, (1920, 1080));
                format!("{:?}", specs.iter().find(|(i, _)| *i == idx).unwrap().1.transform)
            }
        };
        with(50.0) == with(200.0)
    }

    /// Uniform Scale is read as the render reads it, so Scale Width is greyed out exactly when the
    /// render ignores it: Motion and Transform read the stored value even when `effects.addKeyframe`
    /// gave Uniform Scale a keyframe that differs from it, graphic layers read the keyframe; a
    /// missing or non-boolean Uniform Scale (an older or damaged project) counts as each reads it.
    #[test]
    fn uniform_scale_counts_as_the_render_reads_it() {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let (clip, start) = {
            let it = &s.active_sequence().unwrap().video_tracks[0].items[0];
            (it.id, it.start)
        };
        // Motion's Uniform Scale on, with a keyframe that says off (the command allows it)
        let added = s.execute("effects.addKeyframe", json!({"clip": clip.0, "effect": "motion", "param": "uniform_scale", "time": start.0})).unwrap();
        let mt = Tick(added["mediaTime"].as_i64().unwrap());
        s.execute("effects.setKeyframe", json!({"clip": clip.0, "effect": "motion", "param": "uniform_scale", "mediaTime": mt.0, "value": false})).unwrap();
        let seq = s.active_sequence().unwrap().clone();
        let it = seq.find_item(clip).unwrap().1.clone();
        let motion = it.effects.iter().position(|e| e.effect == "motion").unwrap();
        let uniform = |it: &TrackItem, idx: usize| it.effects[idx].params["uniform_scale"].clone();
        assert_eq!(uniform(&it, motion).value, ParamValue::Bool(true));
        assert_eq!(uniform(&it, motion).value_at(mt), ParamValue::Bool(false), "the keyframe differs from the stored value");
        // the same on a graphic layer and on Transform, each also with Uniform Scale missing and non-boolean
        let mut it = it;
        it.effects.push(filmcraft_project::graphic::new_text_layer("A", Default::default(), 20.0));
        it.effects.push(filmcraft_project::find_effect("transform").unwrap().instance());
        let (layer, transform) = (it.effects.len() - 2, it.effects.len() - 1);
        for idx in [layer, transform] {
            let p = it.effects[idx].params.get_mut("uniform_scale").unwrap();
            p.add_keyframe(mt);
            p.keyframes[0].value = ParamValue::Bool(false);
        }
        let variants = |idx: usize| {
            let mut missing = it.clone();
            missing.effects[idx].params.remove("uniform_scale");
            let mut odd = it.clone();
            odd.effects[idx].params.get_mut("uniform_scale").unwrap().value = ParamValue::Float(1.0);
            [("keyframed", it.clone()), ("missing", missing), ("non-boolean", odd)]
        };
        for idx in [motion, layer] {
            for (case, it) in variants(idx) {
                let e = &it.effects[idx];
                let render = render_ignores_scale_width(&seq, &it, idx, mt);
                assert_eq!(keys::uniform_scale_ignores(&it, e, "scale_width", mt), render, "{} ({case})", e.effect);
            }
        }
        // the render ignores Motion's Scale Width by its stored value, a graphic layer's by the keyframe
        assert!(render_ignores_scale_width(&seq, &variants(motion)[0].1, motion, mt));
        assert!(!render_ignores_scale_width(&seq, &variants(layer)[0].1, layer, mt));
        // Transform (`gpufx`, `vfx::distort`): the stored value, missing or non-boolean = off
        for ((case, it), render) in variants(transform).into_iter().zip([true, false, false]) {
            assert_eq!(keys::uniform_scale_ignores(&it, &it.effects[transform], "scale_width", mt), render, "transform ({case})");
        }
    }
}
