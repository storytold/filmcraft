//! The `PropertyRows` rows of the Effect Controls panel.

use craft::timeline::ui::RowEvent;
use craft::timeline::ui::{NavigatorState, PropertyRowInfo, PropertyRowsOutput, RowKey, RowKind};
use craft::ui::contract::CollectionEvent;
use filmcraft_project::{ClipId, EffectDef, EffectInstance, ParamValue, TrackItem, TrackKind};
use filmcraft_time::Tick;
use serde_json::json;
use std::hash::{Hash, Hasher};

use super::ParamAt;
use super::keys::LaneKeys;
use crate::FilmcraftApp;

/// What a row's cells show.
#[derive(Clone, Debug, Hash, PartialEq)]
pub(crate) enum RowContent {
    /// The heading over one clip's rows: Video or Audio.
    Heading(TrackKind),
    /// An effect's group row.
    Group { effect: usize },
    /// A disclosure for parameters sharing a group within this effect.
    ParamGroup { effect: usize, group: &'static str },
    /// The button opening an effect's custom editor.
    CustomSetup { effect: usize },
    /// Why an audio plug-in effect cannot run here.
    PluginMissing { effect: usize },
    /// The button opening an audio plug-in's own editor window.
    PluginEditor { effect: usize },
    /// The disclosure over an audio plug-in's parameters, closed until opened.
    PluginParams { effect: usize },
    /// The mask creation tools for an effect.
    MaskTools { effect: usize },
    /// A mask's group row.
    MaskGroup { effect: usize, mask: usize },
    /// A mask's inverted control.
    MaskInverted { effect: usize, mask: usize },
    /// A parameter's value row.
    Param { effect: usize, mask: Option<usize>, param: &'static str },
    /// A parameter's detail row with its list and lane.
    Detail { effect: usize, mask: Option<usize>, param: &'static str, speed: bool },
}

pub(crate) fn row_key(clip: ClipId, content: &RowContent) -> RowKey {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    clip.0.hash(&mut hash);
    content.hash(&mut hash);
    RowKey::new(hash.finish())
}

/// The rows of one pass: the row infos, what each row shows, and each row's lane keys, in row order.
#[derive(Default)]
pub(crate) struct RowsBuild {
    /// The rows, without keys: the keys live in `lanes` and are attached when the rows are shown.
    pub infos: Vec<PropertyRowInfo<'static>>,
    /// What each row shows.
    pub content: Vec<RowContent>,
    /// The keys of each row's lane.
    pub lanes: Vec<LaneKeys>,
}

/// Adds the group row of every effect of `it` and the rows of its parameters to `b`.
pub(crate) fn effect_rows(app: &mut FilmcraftApp, b: &mut RowsBuild, clip: ClipId, it: &TrackItem, mt: Tick) {
    let mut order: Vec<usize> = (0..it.effects.len()).collect();
    order.sort_by_key(|i| !it.effects[*i].def().is_some_and(|d| d.intrinsic));
    let mut after_fixed = false;
    for idx in order {
        let e = &it.effects[idx];
        let Some(def) = e.def() else { continue };
        let separator = if def.intrinsic {
            after_fixed = true;
            false
        } else {
            std::mem::take(&mut after_fixed)
        };
        let open = !app.ui.collapsed_fx.contains(&format!("{}:{idx}", clip.0));
        let selected = app.session.state.selected_effect.as_ref().is_some_and(|s| s.clip == clip && s.index(&it.effects) == Some(idx));
        let content = RowContent::Group { effect: idx };
        let missing =
            filmcraft_project::plugin::is_plugin_id(&e.effect).then(|| filmcraft_project::plugin::missing_reason(&e.effect, e.plugin.as_deref())).flatten();
        let title = if missing.is_some() {
            tlf!("{name} (missing)", name = def.name)
        } else {
            effect_name(&e.effect, def.name, app.session.prefs.general.show_english_labels)
        };
        b.infos.push(
            PropertyRowInfo::new(row_key(clip, &content), RowKind::group(open, Some(e.enabled), None, true), title)
                .selected(selected)
                .separator_above(separator)
                .automation_key(format!("effectControls.effect.{}", e.effect)),
        );
        b.content.push(content);
        b.lanes.push(LaneKeys::default());
        if !open {
            continue;
        }
        if missing.is_some() {
            // a short name, so a narrow panel does not cut it; the reason is the row's info button
            let content = RowContent::PluginMissing { effect: idx };
            b.infos.push(
                PropertyRowInfo::new(row_key(clip, &content), RowKind::Plain, tl!("Plug-in missing").to_owned())
                    .depth(1)
                    .automation_key(format!("effectControls.effect.{}.missing", e.effect)),
            );
            b.content.push(content);
            b.lanes.push(LaneKeys::default());
        }
        if crate::panels::audio_fx_editor::has_editor(&e.effect) {
            let content = RowContent::CustomSetup { effect: idx };
            b.infos.push(PropertyRowInfo::new(row_key(clip, &content), RowKind::Plain, tl!("Custom Setup").to_owned()).depth(1));
            b.content.push(content);
            b.lanes.push(LaneKeys::default());
        }
        // A plug-in can have hundreds of parameters: they fold under one closed disclosure.
        if filmcraft_project::plugin::is_plugin_id(&e.effect) && missing.is_none() {
            let content = RowContent::PluginEditor { effect: idx };
            b.infos.push(PropertyRowInfo::new(row_key(clip, &content), RowKind::Plain, tl!("Plug-in Window").to_owned()).depth(1));
            b.content.push(content);
            b.lanes.push(LaneKeys::default());
        }
        if filmcraft_project::plugin::is_plugin_id(&e.effect) && !plugin_params_row(app, b, clip, idx, e, def) {
            continue;
        }
        // Emit each group at its first member. Extensions can append more members after other groups.
        let mut seen = std::collections::HashSet::new();
        for pd in &def.params {
            let Some(group) = pd.group else {
                param_row(app, b, ParamAt { clip, it, idx, e, mask: None, pd }, mt);
                continue;
            };
            if !e.params.contains_key(pd.id) || !seen.insert(group) {
                continue;
            }
            let open = !app.ui.collapsed_fx.contains(&group_key(clip, idx, group));
            let content = RowContent::ParamGroup { effect: idx, group };
            b.infos.push(
                PropertyRowInfo::new(row_key(clip, &content), RowKind::group(open, None, None, false), effect_text(&e.effect, group))
                    .depth(1)
                    .automation_key(format!("effectControls.{}.group.{}", e.effect, pd.id)),
            );
            b.content.push(content);
            b.lanes.push(LaneKeys::default());
            if open {
                for member in def.params.iter().filter(|p| p.group == Some(group)) {
                    param_row(app, b, ParamAt { clip, it, idx, e, mask: None, pd: member }, mt);
                }
            }
        }
        if crate::panels::masks::maskable(e) {
            crate::panels::masks::mask_rows(app, b, clip, it, idx, e, mt);
        }
    }
}

fn group_key(clip: ClipId, idx: usize, group: &str) -> String {
    format!("group:{}:{idx}:{group}", clip.0)
}

/// The key under which `expanded_fx` keeps a plug-in instance's Parameters section open.
fn plugin_params_key(clip: ClipId, idx: usize, effect: &str) -> String {
    format!("params:{}:{idx}:{effect}", clip.0)
}

/// Adds the Parameters disclosure of plug-in instance `e` (none without parameters) and says
/// whether its parameter rows follow.
fn plugin_params_row(app: &FilmcraftApp, b: &mut RowsBuild, clip: ClipId, idx: usize, e: &EffectInstance, def: &EffectDef) -> bool {
    if !def.params.iter().any(|p| e.params.contains_key(p.id)) {
        return false;
    }
    let open = app.ui.expanded_fx.contains(&plugin_params_key(clip, idx, &e.effect));
    let content = RowContent::PluginParams { effect: idx };
    b.infos.push(
        PropertyRowInfo::new(row_key(clip, &content), RowKind::group(open, None, None, false), tl!("Parameters").to_owned())
            .depth(1)
            .automation_key(format!("effectControls.effect.{}.parameters", e.effect)),
    );
    b.content.push(content);
    b.lanes.push(LaneKeys::default());
    open
}

/// A word effect `effect` shows: a built-in effect's is translated, while a third-party plug-in's
/// names (its own, its parameters', its choices') are the vendor's words and stay as they are, so
/// a plug-in's "Shape" never turns into a catalog entry's translation.
pub(crate) fn effect_text(effect: &str, text: &str) -> String {
    if filmcraft_project::plugin::is_plugin_id(effect) { text.to_owned() } else { crate::i18n::t(text).to_owned() }
}

/// An effect's heading: a built-in effect's name follows the "show English labels" preference, a
/// third-party plug-in's stays the vendor's.
fn effect_name(effect: &str, name: &str, show_english: bool) -> String {
    if filmcraft_project::plugin::is_plugin_id(effect) { name.to_owned() } else { crate::i18n::display_name(name, show_english).into_owned() }
}

/// Keep the visible property name first, including when the group heading has scrolled away.
/// The info button of a missing plug-in's row: why it cannot run here, in full.
pub(super) fn plugin_missing_cell(ui: &mut egui::Ui, e: &filmcraft_project::EffectInstance) {
    use craft::behavior::IconId;
    use craft::ui::buttons::IconButton;
    use craft::ui::contract::{Props as _, Show as _};
    let Some(reason) = filmcraft_project::plugin::missing_reason(&e.effect, e.plugin.as_deref()) else { return };
    let text = tlf!("Missing plug-in: {reason}. The audio passes through unchanged.", reason);
    IconButton::new(IconId::new("info")).label(text.clone()).tooltip(text).automation_key(format!("effectControls.effect.{}.missingInfo", e.effect)).show(ui);
}

pub(super) fn param_label(effect: &str, pd: &filmcraft_project::ParamDef) -> String {
    let label = effect_text(effect, pd.label);
    match pd.group {
        Some(group) => format!("{label} ({})", effect_text(effect, group)),
        None => label,
    }
}

/// Adds the row of parameter `at` to `b`.
pub(crate) fn param_row(app: &mut FilmcraftApp, b: &mut RowsBuild, at: ParamAt<'_>, mt: Tick) {
    let ParamAt { clip, it, idx, e, mask, pd } = at;
    let param = match mask {
        Some(m) => e.masks.get(m).and_then(|m| m.param(pd.id)),
        None => e.params.get(pd.id),
    };
    let Some(param) = param else { return };
    let pkey = mask.map_or_else(|| pd.id.to_owned(), |m| format!("mask{m}.{}", pd.id));
    let graph = graph_key(clip, idx, &pkey);
    let graphable = is_graphable(&param.value);
    let enabled = mask.is_some() || !super::keys::param_disabled(it, e, pd.id, mt);
    let animated = param.is_animated();
    let open = app.ui.expanded_fx.contains(&graph);
    let navigator = (pd.animatable && animated)
        .then(|| NavigatorState::new(param.prev_keyframe(mt).is_some(), param.next_keyframe(mt).is_some(), param.keyframes.iter().any(|k| k.time == mt)));
    let content = RowContent::Param { effect: idx, mask, param: pd.id };
    let key = row_key(clip, &content);
    let row = PropertyRowInfo::new(
        key,
        RowKind::property(pd.animatable.then_some(animated), (animated && graphable).then_some(open), navigator, mask.is_none()),
        param_label(&e.effect, pd),
    )
    // a plug-in's parameters stand inside its Parameters disclosure
    .depth(if pd.group.is_some() || filmcraft_project::plugin::is_plugin_id(&e.effect) { 2 } else { 1 })
    .enabled(enabled)
    .bounds(craft::timeline::time::TimeRange::new(craft::timeline::time::Tick(it.start.0), craft::timeline::time::Tick(it.duration.0)))
    .automation_key(format!("effectControls.{}.{pkey}", e.effect));
    b.infos.push(row);
    b.content.push(content);
    b.lanes.push(super::keys::lane_keys(clip, it, idx, mask, pd.id, param));
    if animated && graphable && open {
        for speed in [false, true] {
            let content = RowContent::Detail { effect: idx, mask, param: pd.id, speed };
            b.infos.push(PropertyRowInfo::new(row_key(clip, &content), RowKind::Detail, "").enabled(enabled));
            b.content.push(content);
            b.lanes.push(LaneKeys::default());
        }
    }
}

/// Whether a value has a graph: the one statement of which values are graphable.
pub(crate) fn is_graphable(value: &ParamValue) -> bool {
    matches!(value, ParamValue::Float(_) | ParamValue::Vec2(_))
}

/// The expansion key shared by effect and mask parameter graphs.
pub(crate) fn graph_key(clip: ClipId, idx: usize, pid: &str) -> String {
    format!("graph:{}:{idx}:{pid}", clip.0)
}

/// Shows the control for opening an effect's custom editor.
pub(crate) fn custom_setup_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, idx: usize, effect: &str) {
    use craft::ui::buttons::Button;
    use craft::ui::contract::{Props as _, Show as _};

    if Button::new(tl!("Edit…")).automation_key(format!("effectControls.effect.{effect}.edit")).show(ui).clicked() {
        crate::panels::audio_fx_editor::open(app, ui.ctx(), crate::panels::audio_fx_editor::FxTarget::Clip { clip: clip.0, index: idx });
    }
}

/// The button of a plug-in's own editor window; disabled, saying why, without one.
pub(crate) fn plugin_editor_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, idx: usize, effect: &str) {
    use craft::ui::buttons::Button;
    use craft::ui::contract::{Props as _, Show as _};

    let unavailable = crate::panels::plugin_editor::unavailable(effect);
    let mut button = Button::new(tl!("Open editor")).enabled(unavailable.is_none()).automation_key(format!("effectControls.effect.{effect}.openEditor"));
    if let Some(why) = unavailable {
        button = button.tooltip(why);
    }
    if button.show(ui).clicked() {
        crate::panels::plugin_editor::open(app, ui.ctx(), &crate::panels::audio_fx_editor::FxTarget::Clip { clip: clip.0, index: idx });
    }
}

/// Shows the menu requested for an effect group in the collection.
pub(crate) fn effect_menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, out: &PropertyRowsOutput, build: &RowsBuild) {
    use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
    use craft::ui::menu::{Menu, MenuItem};

    let Some(request) = &out.items.menu else { return };
    let Some(pos) = build.infos.iter().position(|row| row.key == request.key) else { return };
    let Some(content) = build.content.get(pos) else { return };
    if let RowContent::MaskGroup { effect, mask } = content {
        let mut remove = false;
        Menu::context(tl!("Mask"), &out.items.response).show(ui, |ui, _| {
            remove = MenuItem::new(tl!("Delete Mask")).show(ui).ran;
        });
        if remove && let Err(err) = app.session.execute("masks.remove", json!({"clip": clip.0, "effect": effect, "mask": mask})) {
            app.ui.status = err.to_string();
        }
        return;
    }
    let RowContent::Group { effect: idx } = content else { return };
    let Some(effect) = it.effects.get(*idx) else { return };
    let Some(def) = effect.def() else { return };
    let mut save = false;
    let mut clear = false;
    let mut reset = false;
    let mut apply_preset: Option<String> = None;
    let fx_id = effect.effect.clone();
    let presets: Vec<String> = app.session.presets.all().into_iter().filter(|p| p.effects.iter().any(|x| x.effect == fx_id)).map(|p| p.name).collect();
    let (up, down) = if def.intrinsic { (None, None) } else { crate::panels::effect_order::neighbours(it, *idx) };
    let mut move_to = None;
    let title = effect_name(&effect.effect, def.name, app.session.prefs.general.show_english_labels);
    Menu::context(title, &out.items.response).show(ui, |ui, _| {
        if let Some(up) = up
            && MenuItem::new(tl!("Move Up")).automation_key(format!("effectControls.effect.{}.moveUp", effect.effect)).show(ui).ran
        {
            move_to = Some(up);
        }
        if let Some(down) = down
            && MenuItem::new(tl!("Move Down")).automation_key(format!("effectControls.effect.{}.moveDown", effect.effect)).show(ui).ran
        {
            move_to = Some(down);
        }
        save = MenuItem::new(tl!("Save Preset…")).automation_key(format!("effectControls.effect.{}.savePreset", effect.effect)).show(ui).ran;
        // Presets that configure this effect: choosing one replaces this instance's settings in
        // place instead of adding a duplicate effect below it.
        Menu::submenu_row_keyed(ui, tl!("Apply Preset"), format!("effectControls.effect.{fx_id}.applyPreset"), true, None, |ui, _| {
            if presets.is_empty() {
                let _ = MenuItem::new(tl!("No Presets for This Effect")).show(ui);
            }
            for name in &presets {
                let item = MenuItem::new(crate::i18n::t(name).to_owned()).automation_key(format!("effectControls.effect.{fx_id}.applyPreset.{name}"));
                if item.show(ui).ran {
                    apply_preset = Some(name.clone());
                }
            }
        });
        reset = MenuItem::new(tl!("Reset Effect")).automation_key(format!("effectControls.effect.{}.resetEffect", effect.effect)).show(ui).ran;
        if !def.intrinsic {
            crate::menus::menu_divider(ui);
            clear = MenuItem::new(tl!("Clear")).show(ui).ran;
        }
    });
    if save {
        crate::panels::presets::open_save(app, ui.ctx(), clip.0, vec![*idx], def.name);
    }
    if let Some(name) = apply_preset
        && let Err(err) = app.session.execute("presets.applyEffect", json!({"clip": clip.0, "index": idx, "preset": name}))
    {
        app.ui.status = err.to_string();
    }
    if let Some(to) = move_to
        && let Err(err) = app.session.execute("effects.move", json!({"clip": clip.0, "from": idx, "to": to}))
    {
        app.ui.status = err.to_string();
    }
    if reset && let Err(err) = app.session.execute("effects.reset", json!({"clip": clip.0, "index": idx})) {
        app.ui.status = err.to_string();
    }
    if clear && let Err(err) = app.session.execute("effects.remove", json!({"clip": clip.0, "index": idx})) {
        app.ui.status = err.to_string();
    }
}

/// Runs the row events of `out` (twirl, gate, stopwatch, navigator, reset) on `clip`.
pub(crate) fn handle_events(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, out: &PropertyRowsOutput, build: &RowsBuild) {
    effect_menu(app, ui, clip, it, out, build);
    let mt = super::effect_time_now(it, app.session.playhead(), app.session.sequence_rate());
    for event in &out.items.events {
        let CollectionEvent::Item(key, event) = event else { continue };
        let Some(pos) = build.infos.iter().position(|row| row.key == *key) else { continue };
        let Some(content) = build.content.get(pos) else { continue };
        // A press on a row is a press in this panel, whether a pointer or an access click made it: the panel takes the
        // focus, as a press in any panel body does.
        if matches!(event, RowEvent::Pressed) {
            app.ui.focused = crate::dock::PanelKind::EffectControls;
        }
        // Set when the press picks a new effect or mask target: only an effect heading or an unselected mask row does.
        let mut supersedes = false;
        let command = match content {
            RowContent::Group { effect: idx } => match event {
                RowEvent::Open(open) => {
                    let key = format!("{}:{idx}", clip.0);
                    app.ui.collapsed_fx.retain(|k| k != &key);
                    if !open {
                        app.ui.collapsed_fx.push(key);
                    }
                    None
                }
                RowEvent::Gate(_) => Some(("effects.toggleEnabled", json!({"clip": clip.0, "index": idx}))),
                RowEvent::Reset => Some(("effects.reset", json!({"clip": clip.0, "index": idx}))),
                RowEvent::Pressed => {
                    supersedes = true;
                    Some(("effects.select", json!({"clip": clip.0, "effect": idx})))
                }
                _ => None,
            },
            RowContent::PluginParams { effect } => {
                if let RowEvent::Open(open) = event
                    && let Some(e) = it.effects.get(*effect)
                {
                    let key = plugin_params_key(clip, *effect, &e.effect);
                    app.ui.expanded_fx.retain(|k| k != &key);
                    if *open {
                        app.ui.expanded_fx.push(key);
                    }
                }
                None
            }
            RowContent::ParamGroup { effect, group } => {
                if let RowEvent::Open(open) = event {
                    let key = group_key(clip, *effect, group);
                    app.ui.collapsed_fx.retain(|k| k != &key);
                    if !open {
                        app.ui.collapsed_fx.push(key);
                    }
                }
                None
            }
            RowContent::MaskGroup { effect, mask } => match event {
                RowEvent::Open(open) => {
                    let key = format!("mask:{}:{effect}:{mask}", clip.0);
                    app.ui.collapsed_fx.retain(|k| k != &key);
                    if !open {
                        app.ui.collapsed_fx.push(key);
                    }
                    None
                }
                RowEvent::Pressed => {
                    let selected = app.session.state.selected_mask == Some(filmcraft_engine::masks::MaskSel { clip, effect: *effect, mask: *mask });
                    supersedes = !selected;
                    Some(("masks.select", if selected { json!({"none": true}) } else { json!({"clip": clip.0, "effect": effect, "mask": mask}) }))
                }
                _ => None,
            },
            RowContent::Param { effect: idx, mask, param } => {
                let Some(e) = it.effects.get(*idx) else { continue };
                let p = match mask {
                    Some(m) => e.masks.get(*m).and_then(|m| m.param(param)),
                    None => e.params.get(*param),
                };
                let mut args = json!({"clip": clip.0, "effect": idx, "param": param});
                if let Some(mask) = mask {
                    args["mask"] = json!(mask);
                }
                match event {
                    RowEvent::Animate(_) => Some(("effects.toggleAnimation", args)),
                    RowEvent::Graphs(open) => {
                        let pkey = mask.map_or_else(|| (*param).to_owned(), |m| format!("mask{m}.{param}"));
                        let key = graph_key(clip, *idx, &pkey);
                        app.ui.expanded_fx.retain(|k| k != &key);
                        if *open {
                            app.ui.expanded_fx.push(key);
                        }
                        None
                    }
                    RowEvent::Previous | RowEvent::Next => {
                        let at = p.and_then(|p| if matches!(event, RowEvent::Previous) { p.prev_keyframe(mt) } else { p.next_keyframe(mt) });
                        at.map(|at| ("playhead.set", json!({"time": super::timeline_time_of(it, at).0})))
                    }
                    RowEvent::ToggleKey => Some(("effects.addKeyframe", args)),
                    RowEvent::Reset | RowEvent::LabelDoubleClicked if mask.is_none() => Some(("effects.resetParam", args)),
                    RowEvent::Pressed if mask.is_none() => Some(("effects.select", json!({"clip": clip.0, "effect": idx}))),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some((name, args)) = command {
            if let Err(err) = app.session.execute(name, args) {
                app.ui.status = err.to_string();
            } else if supersedes {
                // A pressed effect heading or newly selected mask row is a newer target choice than any
                // keys left selected in the lane. Clear those old keys only after the row selection
                // succeeds; Select All after the press still creates a fresh keyframe selection for the
                // panel's Delete path. Property-name presses and the mask deselect toggle keep the keys.
                app.ui.keyframe_selection.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_vr_gradients_keep_inactive_points_visible_and_protect_their_keys() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let seq = session.state.active_sequence.unwrap();
        let clip = session.active_sequence().unwrap().video_tracks[0].items[0].id;
        let item = std::sync::Arc::make_mut(&mut session.project).sequence_mut(seq).unwrap().find_item_mut(clip).unwrap().1;
        let mut old = filmcraft_project::find_effect("vr_color_gradients").unwrap().instance();
        let start = item.start;
        let mid = item.effect_time_at(start + Tick::from_seconds_f64(0.5));
        old.params.remove("point_count");
        for ids in &filmcraft_project::effect::VR_GRADIENT_POINTS[3..] {
            for &id in ids {
                old.params.remove(id);
            }
        }
        item.effects = vec![old];
        session.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.focused = crate::dock::PanelKind::EffectControls;
        let enabled = |app: &mut FilmcraftApp, id: &str| {
            let (_, item, _) = super::super::selected_clips(app).remove(0);
            let mut rows = RowsBuild::default();
            effect_rows(app, &mut rows, clip, &item, Tick::ZERO);
            let index = rows.content.iter().position(|row| matches!(row, RowContent::Param { param, .. } if *param == id)).unwrap();
            rows.infos[index].enabled
        };
        assert!(enabled(&mut app, "point_count"));
        assert!(enabled(&mut app, "c3"));
        assert!(!enabled(&mut app, "p4_lon"));
        assert!(app.session.active_sequence().unwrap().find_item(clip).unwrap().1.effects[0].param("point_count").is_none());
        let count = |app: &mut FilmcraftApp, value: &str| {
            app.session.execute("effects.setParam", json!({"clip":clip.0,"effect":0,"param":"point_count","value":value})).unwrap();
        };
        count(&mut app, "8");
        assert!(enabled(&mut app, "p8_lon"));
        for (time, value) in [(start, 20.0), (start + Tick::from_seconds_f64(1.0), 80.0)] {
            let params = json!({"clip":clip.0,"effect":0,"param":"p4_lon","value":value,"keyframe":true,"time":time.0});
            app.session.execute("effects.setParam", params).unwrap();
        }
        let midpoint = |app: &FilmcraftApp| app.session.active_sequence().unwrap().find_item(clip).unwrap().1.effects[0].f64_at("p4_lon", mid);
        count(&mut app, "1");
        assert!(!enabled(&mut app, "p8_lon"));
        assert!(!enabled(&mut app, "c2"));
        assert!(enabled(&mut app, "p1_lat"));
        assert!(super::super::select_all_keyframes(&mut app));
        assert!(app.ui.keyframe_selection.is_empty());
        assert_eq!(midpoint(&app), 50.0);
        app.session.execute("effects.resetParam", json!({"clip":clip.0,"effect":0,"param":"point_count"})).unwrap();
        assert!(enabled(&mut app, "c3"));
        assert!(!enabled(&mut app, "c4"));
        app.session.execute("edit.undo", json!({})).unwrap();
        assert!(!enabled(&mut app, "c3"));
        app.session.execute("edit.redo", json!({})).unwrap();
        assert!(enabled(&mut app, "c3"));
        count(&mut app, "8");
        assert_eq!(midpoint(&app), 50.0);
        assert!(super::super::select_all_keyframes(&mut app));
        assert_eq!(app.ui.keyframe_selection.len(), 2);
        assert!(app.ui.keyframe_selection.iter().all(|k| k.param == "p4_lon"));
    }

    /// A third-party plug-in's names are the vendor's words: in a translated interface its name,
    /// its parameters and its choices stay as written even where they match a catalog entry
    /// (Italian "Shape" is "Forma"), while a built-in effect's labels still translate.
    #[test]
    fn plugin_names_stay_verbatim_in_translated_ui() {
        use filmcraft_project::plugin::{PluginDescriptor, PluginFormat, PluginParam, PluginParamKind};
        struct RestoreLang(egui::Context, craft::i18n::Lang);
        impl Drop for RestoreLang {
            fn drop(&mut self) {
                crate::i18n::set_lang(&self.0, self.1);
            }
        }
        let ctx = egui::Context::default();
        let _restore = RestoreLang(ctx.clone(), crate::i18n::lang());
        crate::i18n::set_lang(&ctx, crate::i18n::code_lang("it").expect("Italian catalog is bundled"));
        assert_eq!(crate::i18n::t("Shape"), "Forma", "sanity check: Shape is an Italian catalog key");

        let plugin = PluginDescriptor {
            format: PluginFormat::Clap,
            uid: "test.verbatim".into(),
            name: "Shape".into(),
            vendor: String::new(),
            version: String::new(),
            path: "/nonexistent/verbatim.clap".into(),
            params: vec![PluginParam {
                id: "0".into(),
                name: "Shape".into(),
                min: 0.0,
                max: 1.0,
                default: 0.0,
                kind: PluginParamKind::Choice { options: vec![("Shape".into(), 0.0), ("Other".into(), 1.0)] },
                display: Vec::new(),
            }],
            inputs: 2,
            outputs: 2,
            native_layout: String::new(),
        };
        filmcraft_project::plugin::remember(&plugin);
        let def = filmcraft_project::find_effect(&plugin.effect_id()).expect("a plug-in definition");
        let pd = def.param("0").unwrap();
        assert_eq!(param_label(def.id, pd), "Shape");
        let filmcraft_project::ParamKind::Choice(options) = &pd.kind else { panic!("a choice") };
        assert_eq!(effect_text(def.id, options[0]), "Shape");

        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let mut item = session.active_sequence().unwrap().audio_tracks[0].items[0].clone();
        item.effects = vec![def.instance()];
        let mut app = FilmcraftApp::new(session, &ctx);
        app.ui.expanded_fx.push(plugin_params_key(item.id, 0, def.id));
        let mut rows = RowsBuild::default();
        effect_rows(&mut app, &mut rows, item.id, &item, Tick::ZERO);
        let labels: Vec<&str> = rows.infos.iter().map(|r| r.label.as_str()).collect();
        assert!(labels.iter().all(|l| !l.contains("Forma")), "{labels:?}");
        assert!(labels.iter().filter(|l| l.starts_with("Shape")).count() >= 2, "the name and the parameter: {labels:?}");

        // a built-in effect's words in the same interface are translated
        let builtin = filmcraft_project::effect_defs().iter().find(|d| d.kind == filmcraft_project::EffectKind::Audio).unwrap();
        assert_eq!(effect_text(builtin.id, "Shape"), "Forma");
    }

    #[test]
    fn folding_one_group_keeps_every_other_property_and_its_row_key() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let mut item = session.active_sequence().unwrap().video_tracks[0].items[0].clone();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        for def in filmcraft_project::effect_defs().iter().filter(|d| d.params.iter().any(|p| p.group.is_some())) {
            item.effects = vec![def.instance()];
            let build = |app: &mut FilmcraftApp| {
                let mut rows = RowsBuild::default();
                effect_rows(app, &mut rows, item.id, &item, Tick::ZERO);
                rows
            };
            let open = build(&mut app);
            let mut group = None;
            let mut headings = std::collections::HashSet::new();
            let mut params = std::collections::HashSet::new();
            for row in &open.content {
                match *row {
                    RowContent::ParamGroup { group: name, .. } => {
                        assert!(headings.insert(name), "{} repeats {name}", def.id);
                        group = Some(name);
                    }
                    RowContent::Param { param, mask: None, .. } => {
                        assert!(params.insert(param));
                        let pd = def.param(param).unwrap();
                        if pd.group.is_some() {
                            assert_eq!(pd.group, group, "{}.{param}", def.id);
                        }
                    }
                    _ => {}
                }
            }
            assert_eq!(params.len(), def.params.len(), "{}", def.id);
            for name in headings {
                app.ui.collapsed_fx.push(group_key(item.id, 0, name));
                let folded = build(&mut app);
                app.ui.collapsed_fx.clear();
                let expected: Vec<_> = open
                    .infos
                    .iter()
                    .zip(&open.content)
                    .filter_map(|(info, row)| {
                        if let RowContent::Param { param, mask: None, .. } = row
                            && def.param(param).unwrap().group == Some(name)
                        {
                            return None;
                        }
                        Some(info.key)
                    })
                    .collect();
                assert_eq!(folded.infos.iter().map(|r| r.key).collect::<Vec<_>>(), expected, "{} / {name}", def.id);
            }
        }
    }
}
