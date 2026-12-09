//! The `PropertyRows` rows of the Effect Controls panel.

use craft::timeline::ui::RowEvent;
use craft::timeline::ui::{NavigatorState, PropertyRowInfo, PropertyRowsOutput, RowKey, RowKind};
use craft::ui::contract::CollectionEvent;
use filmcraft_project::{ClipId, ParamValue, TrackItem, TrackKind};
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
    /// The button opening an effect's custom editor.
    CustomSetup { effect: usize },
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
        b.infos.push(
            PropertyRowInfo::new(row_key(clip, &content), RowKind::group(open, Some(e.enabled), None, true), crate::i18n::t(def.name).to_owned())
                .selected(selected)
                .separator_above(separator)
                .automation_key(format!("effectControls.effect.{}", e.effect)),
        );
        b.content.push(content);
        b.lanes.push(LaneKeys::default());
        if !open {
            continue;
        }
        if crate::panels::audio_fx_editor::has_editor(&e.effect) {
            let content = RowContent::CustomSetup { effect: idx };
            b.infos.push(PropertyRowInfo::new(row_key(clip, &content), RowKind::Plain, tl!("Custom Setup").to_owned()).depth(1));
            b.content.push(content);
            b.lanes.push(LaneKeys::default());
        }
        for pd in &def.params {
            param_row(app, b, ParamAt { clip, it, idx, e, mask: None, pd }, mt);
        }
        if crate::panels::masks::maskable(e) {
            crate::panels::masks::mask_rows(app, b, clip, it, idx, e, mt);
        }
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
    let enabled = mask.is_some() || !super::keys::uniform_scale_ignores(it, e, pd.id, mt);
    let animated = param.is_animated();
    let open = app.ui.expanded_fx.contains(&graph);
    let navigator = (pd.animatable && animated)
        .then(|| NavigatorState::new(param.prev_keyframe(mt).is_some(), param.next_keyframe(mt).is_some(), param.keyframes.iter().any(|k| k.time == mt)));
    let content = RowContent::Param { effect: idx, mask, param: pd.id };
    let key = row_key(clip, &content);
    let row = PropertyRowInfo::new(
        key,
        RowKind::property(pd.animatable.then_some(animated), (animated && graphable).then_some(open), navigator, mask.is_none()),
        crate::i18n::t(pd.label).to_owned(),
    )
    // A mask's properties stand at its effect's property indent, as production's did, under the mask's own row.
    .depth(1)
    .enabled(enabled)
    .bounds(craft::timeline::time::TimeRange::new(craft::timeline::time::Tick(it.start.0), craft::timeline::time::Tick(it.duration.0)))
    .automation_key(format!("effectControls.{}.{pkey}", e.effect));
    b.infos.push(row);
    b.content.push(content);
    b.lanes.push(super::keys::lane_keys(clip, it, idx, mask, pd.id, param));
    if animated && graphable && open {
        // Time Remapping's speed is already a percentage curve.
        let graphs: &[bool] = if at.is_remap_speed() { &[true] } else { &[false, true] };
        for &speed in graphs {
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
    Menu::context(crate::i18n::t(def.name).to_owned(), &out.items.response).show(ui, |ui, _| {
        save = MenuItem::new(tl!("Save Preset…")).automation_key(format!("effectControls.effect.{}.savePreset", effect.effect)).show(ui).ran;
        if !def.intrinsic {
            clear = MenuItem::new(tl!("Clear")).show(ui).ran;
        }
    });
    if save {
        crate::panels::presets::open_save(app, ui.ctx(), clip.0, vec![*idx], def.name);
    }
    if clear && let Err(err) = app.session.execute("effects.remove", json!({"clip": clip.0, "index": idx})) {
        app.ui.status = err.to_string();
    }
}

/// Runs the row events of `out` (twirl, gate, stopwatch, navigator, reset) on `clip`.
pub(crate) fn handle_events(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, out: &PropertyRowsOutput, build: &RowsBuild) {
    effect_menu(app, ui, clip, it, out, build);
    let mt = super::effect_time_now(it, app.session.playhead());
    for event in &out.items.events {
        let CollectionEvent::Item(key, event) = event else { continue };
        let Some(pos) = build.infos.iter().position(|row| row.key == *key) else { continue };
        let Some(content) = build.content.get(pos) else { continue };
        // A press on a row is a press in this panel, whether a pointer or an access click made it: the panel takes the
        // focus, as a press in any panel body does.
        if matches!(event, RowEvent::Pressed) {
            app.ui.focused = crate::dock::PanelKind::EffectControls;
        }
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
                RowEvent::Pressed => Some(("effects.select", json!({"clip": clip.0, "effect": idx}))),
                _ => None,
            },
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
        if let Some((name, args)) = command
            && let Err(err) = app.session.execute(name, args)
        {
            app.ui.status = err.to_string();
        }
    }
}//! The `PropertyRows` rows of the Effect Controls panel.

use craft::timeline::ui::RowEvent;
use craft::timeline::ui::{NavigatorState, PropertyRowInfo, PropertyRowsOutput, RowKey, RowKind};
use craft::ui::contract::CollectionEvent;
use filmcraft_project::{ClipId, ParamValue, TrackItem, TrackKind};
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
    /// The button opening an effect's custom editor.
    CustomSetup { effect: usize },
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
        b.infos.push(
            PropertyRowInfo::new(row_key(clip, &content), RowKind::group(open, Some(e.enabled), None, true), crate::i18n::t(def.name).to_owned())
                .selected(selected)
                .separator_above(separator)
                .automation_key(format!("effectControls.effect.{}", e.effect)),
        );
        b.content.push(content);
        b.lanes.push(LaneKeys::default());
        if !open {
            continue;
        }
        if crate::panels::audio_fx_editor::has_editor(&e.effect) {
            let content = RowContent::CustomSetup { effect: idx };
            b.infos.push(PropertyRowInfo::new(row_key(clip, &content), RowKind::Plain, tl!("Custom Setup").to_owned()).depth(1));
            b.content.push(content);
            b.lanes.push(LaneKeys::default());
        }
        for pd in &def.params {
            param_row(app, b, ParamAt { clip, it, idx, e, mask: None, pd }, mt);
        }
        if crate::panels::masks::maskable(e) {
            crate::panels::masks::mask_rows(app, b, clip, it, idx, e, mt);
        }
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
    let enabled = mask.is_some() || !super::keys::uniform_scale_ignores(it, e, pd.id, mt);
    let animated = param.is_animated();
    let open = app.ui.expanded_fx.contains(&graph);
    let navigator = (pd.animatable && animated)
        .then(|| NavigatorState::new(param.prev_keyframe(mt).is_some(), param.next_keyframe(mt).is_some(), param.keyframes.iter().any(|k| k.time == mt)));
    let content = RowContent::Param { effect: idx, mask, param: pd.id };
    let key = row_key(clip, &content);
    let row = PropertyRowInfo::new(
        key,
        RowKind::property(pd.animatable.then_some(animated), (animated && graphable).then_some(open), navigator, mask.is_none()),
        crate::i18n::t(pd.label).to_owned(),
    )
    // A mask's properties stand at its effect's property indent, as production's did, under the mask's own row.
    .depth(1)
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
    Menu::context(crate::i18n::t(def.name).to_owned(), &out.items.response).show(ui, |ui, _| {
        save = MenuItem::new(tl!("Save Preset…")).automation_key(format!("effectControls.effect.{}.savePreset", effect.effect)).show(ui).ran;
        if !def.intrinsic {
            clear = MenuItem::new(tl!("Clear")).show(ui).ran;
        }
    });
    if save {
        crate::panels::presets::open_save(app, ui.ctx(), clip.0, vec![*idx], def.name);
    }
    if clear && let Err(err) = app.session.execute("effects.remove", json!({"clip": clip.0, "index": idx})) {
        app.ui.status = err.to_string();
    }
}

/// Runs the row events of `out` (twirl, gate, stopwatch, navigator, reset) on `clip`.
pub(crate) fn handle_events(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, out: &PropertyRowsOutput, build: &RowsBuild) {
    effect_menu(app, ui, clip, it, out, build);
    let mt = super::effect_time_now(it, app.session.playhead());
    for event in &out.items.events {
        let CollectionEvent::Item(key, event) = event else { continue };
        let Some(pos) = build.infos.iter().position(|row| row.key == *key) else { continue };
        let Some(content) = build.content.get(pos) else { continue };
        // A press on a row is a press in this panel, whether a pointer or an access click made it: the panel takes the
        // focus, as a press in any panel body does.
        if matches!(event, RowEvent::Pressed) {
            app.ui.focused = crate::dock::PanelKind::EffectControls;
        }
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
                RowEvent::Pressed => Some(("effects.select", json!({"clip": clip.0, "effect": idx}))),
                _ => None,
            },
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
        if let Some((name, args)) = command
            && let Err(err) = app.session.execute(name, args)
        {
            app.ui.status = err.to_string();
        }
    }
}
