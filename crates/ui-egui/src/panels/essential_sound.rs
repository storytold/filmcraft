//! Essential Sound: audio types, presets, clip processing and volume.

use std::cell::RefCell;

use craft::behavior::{DisplayOrder, EditEvent, IconId, ItemSource, Mixed, SelectionChange};
use craft::ui::buttons::{Button, ToggleButton};
use craft::ui::choice::{Segmented, Switch};
use craft::ui::contract::{
    Bind, CollectionEvent, Entry, FieldLayout, Gap, LabelKind, LeadSource, Props as _, RowAlign, Show as _, ShowCollection as _, ShowContainer as _, SideLabel,
    Sizing,
};
use craft::ui::display::{Shade, Text};
use craft::ui::form::{Field, FieldDecimals, SliderField, SliderFieldLayout};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::{List, ListRow, TreeLeaves};
use craft::ui::patterns::presets::{NamedPresetEvent, NamedPresetRow, NamedPresetStyle, PickerField, PresetPicker, PresetRow, PresetSource, PresetState};
use craft::ui::pickers::Select;
use craft::ui::runtime::env::UnitKind;
use craft::ui::sections::{FooterEdge, HeaderStrength, Panel, Section as UiSection, TitleRow};
use craft::ui::tabs::{Tab, TabKind, TabStrip};
use craft::ui::text::NumberLook;
use craft::ui::text::{FieldLook, NumberField};
use craft::ui::value_drag::Slider;
use filmcraft_project::TrackItem;
use filmcraft_project::essential::{self as es, AudioType, EssentialSound, Section, Slot};
use serde::Serialize;
use serde_json::{Value, json};

use crate::FilmcraftApp;

/// The unit a slider shows: a kind the framework knows, or plain text for a quantity it has no kind for.
#[derive(Clone, Copy)]
enum Unit {
    Kind(UnitKind),
    Text(&'static str),
}

enum Action {
    Command(&'static str, Value),
    Edit(String, EditEvent<Value>, Value),
    Notice(String),
}

type Actions = RefCell<Vec<Action>>;

struct Tabs;
impl DisplayOrder<usize> for Tabs {
    fn len(&self) -> usize {
        2
    }
    fn key(&self, at: usize) -> usize {
        at
    }
}
impl ItemSource<usize> for Tabs {}

fn icon(kind: AudioType) -> IconId {
    IconId::new(match kind {
        AudioType::Dialogue => "note",
        AudioType::Music => "music_note",
        AudioType::Sfx => "sound_effect",
        AudioType::Ambience => "ambience",
    })
}

fn command(actions: &Actions, name: &'static str, params: Value) {
    actions.borrow_mut().push(Action::Command(name, params));
}

fn edits<T: Serialize>(actions: &Actions, key: &str, events: impl IntoIterator<Item = EditEvent<T>>, scale: f64) {
    for event in events {
        let event = event.map(|value| {
            let value = serde_json::to_value(value).unwrap_or(Value::Null);
            if scale != 1.0
                && let Some(n) = value.as_f64()
            {
                json!(n * scale)
            } else {
                value
            }
        });
        let value = match &event {
            EditEvent::Begin { before: Mixed::Same(value), .. } => value.clone(),
            _ => event.value().cloned().unwrap_or(Value::Null),
        };
        actions.borrow_mut().push(Action::Edit(key.to_owned(), event, value));
    }
}

fn switch(ui: &mut egui::Ui, actions: &Actions, label: &str, key: &str, value: bool, enabled: bool) {
    let out = Switch::new(Bind::given(value)).label(label.to_string()).enabled(enabled).automation_key(format!("essentialSound.{key}")).show(ui);
    edits(actions, key, out.events, 1.0);
}

/// How a slider shows its value: the range it shows, the factor that turns a shown value into the stored one, and the
/// unit.
struct Shown {
    range: std::ops::RangeInclusive<f64>,
    scale: f64,
    unit: Option<Unit>,
    /// The smallest change, which also gives the decimals the value shows: a tenth for the 0 to 10 amounts ("5.0"),
    /// whole steps for milliseconds ("800 ms").
    step: f64,
}

impl Shown {
    /// The stored value as it is, with no unit.
    fn plain(range: std::ops::RangeInclusive<f64>) -> Self {
        Self { range, scale: 1.0, unit: None, step: 0.1 }
    }
}

fn slider(ui: &mut egui::Ui, actions: &Actions, label: &str, key: &str, value: f64, shown: Shown, enabled: bool) {
    let Shown { range, scale, unit, step } = shown;
    // The value as plain text at the row's end, framed only while edited, with its step's decimals ("5.0"), as
    // production read its sound values beside their sliders; a slot's slider, whose switch above names it, has its
    // value on its own line, as production's.
    let layout = if label.is_empty() { SliderFieldLayout::Inline } else { SliderFieldLayout::Stacked };
    let mut field = SliderField::new(label.to_string(), Bind::given(value), range)
        .step(step)
        .layout(layout)
        .field_decimals(FieldDecimals::Step)
        .field_sizing(craft::ui::contract::Sizing::Content)
        .enabled(enabled)
        .automation_key(format!("essentialSound.{key}"));
    match unit {
        Some(Unit::Kind(kind)) => field = field.unit_kind(kind),
        Some(Unit::Text(text)) => field = field.unit(text),
        None => {}
    }
    let out = craft::ui::runtime::env::with_env(
        ui,
        |overrides| {
            overrides.values.set(NumberLook::Plain);
        },
        |ui| field.show(ui),
    );
    edits(actions, key, out.edit.events, scale);
}

fn slot(ui: &mut egui::Ui, actions: &Actions, label: &str, key: &str, value: Slot, enabled: bool) {
    switch(ui, actions, label, &format!("{key}.on"), value.on, enabled);
    // The slot's slider belongs to its switch: production set it in under the switch's label.
    Stack::new().indent(1).fill_width().show(ui, |ui, _| {
        slider(ui, actions, "", &format!("{key}.amount"), value.amount, Shown::plain(0.0..=10.0), enabled && value.on);
    });
}

fn pick(ui: &mut egui::Ui, actions: &Actions, key: &str, value: &str, names: &[&str], enabled: bool) {
    let entries: Vec<_> = names.iter().map(|name| Entry::new((*name).to_string(), crate::i18n::t(name).to_string())).collect();
    // The list spans the panel, as production's preset lists.
    let out = Select::new(tl!("Preset"), Bind::given(value.to_string()), &entries)
        .sizing(Sizing::FillWidth)
        .enabled(enabled)
        .automation_key(format!("essentialSound.{key}"))
        .show(ui);
    edits(actions, key, out.events, 1.0);
}

fn choice(ui: &mut egui::Ui, actions: &Actions, key: &str, value: u32, entries: &[Entry<u32>], enabled: bool) {
    // The segments are as wide as their words, as production's two-segment choices.
    let out = Segmented::new(key.to_string(), Bind::given(value), entries).enabled(enabled).automation_key(format!("essentialSound.{key}")).show(ui);
    edits(actions, key, out.events, 1.0);
}

/// One edit event of the setting `key` of `clips`.
fn edit(app: &mut FilmcraftApp, clips: &[u64], key: &str, event: &EditEvent<Value>, value: Value) -> Result<Value, String> {
    let mut params = json!({"key": key, "clips": clips, "value": value});
    // essentialSound.set merges changes of one setting unless told a new step begins: a click
    // (a Set) is a step of its own, as a drag is.
    if matches!(event, EditEvent::Set { .. }) {
        params["begin"] = json!(true);
    }
    crate::value_edit::run(app, event, "essentialSound.set", params, &format!("essentialSound:{clips:?}:{key}"))
}

/// Shows the Essential Sound panel for the selected audio clips.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let ids = filmcraft_engine::essential_sound::targets(&app.session, &Value::Null);
    let clips: Vec<u64> = ids.iter().map(|id| id.0).collect();
    let items: Vec<TrackItem> =
        app.session.active_sequence().map(|seq| ids.iter().filter_map(|id| seq.find_item(*id).map(|(_, item)| item.clone())).collect()).unwrap_or_default();
    let presets = filmcraft_engine::essential_sound::presets(&app.session);
    let typed = items.first().and_then(|item| item.essential.clone());
    let same_type = items.iter().all(|item| item.essential.as_ref().map(|s| s.kind) == typed.as_ref().map(|s| s.kind));
    let tab = usize::from(app.ui.essential_sound_tab != "Browse");
    let mut next_tab = tab;
    let actions = Actions::default();
    let disclosure = Disclosure { collapsed: RefCell::new(app.ui.collapsed_fx.clone()), expanded: RefCell::new(app.ui.expanded_fx.clone()) };
    // The footer shows for any selection holding a typed clip, whichever comes first.
    let footer_state = items.iter().find_map(|item| item.essential.clone());
    let mut preset_state = std::mem::take(&mut app.ui.essential_sound_presets);
    Panel::new(tl!("Essential Sound"))
        // Only a footer with the clip's controls in it is ruled off: an empty Edit tab shows no rule.
        .footer_edge(if tab == 1 && footer_state.is_some() { FooterEdge::Ruled } else { FooterEdge::Open })
        .footer(|ui, _| {
            if tab == 1
                && let Some(st) = &footer_state
            {
                footer(ui, &actions, st);
            }
        })
        .show(ui, |ui, _| {
            let tabs = TabStrip::new(tl!("Essential Sound")).kind(TabKind::Text).shown(tab).show_items(ui, &Tabs, &mut |at, _| {
                let name = if *at == 0 { "Browse" } else { "Edit" };
                Tab::new(crate::i18n::t(name).to_string()).automation_key(format!("essentialSound.tab.{name}"))
            });
            for event in tabs.response.events {
                if let CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } = event
                    && let Some(at) = keys.last()
                {
                    next_tab = *at;
                }
            }
            if tab == 0 {
                browse(ui, &actions, &presets, !items.is_empty());
            } else if items.is_empty() {
                super::empty_state(tl!("Select audio clips to edit them here")).show(ui);
            } else {
                let title = if items.len() > 1 { tl!("Multiple Clips Selected").to_string() } else { items[0].name.clone() };
                // The clip's name heads the edit view in emphasised text, as production's bold clip line.
                TitleRow::new(title).strength(HeaderStrength::Section).show(ui);
                if same_type && let Some(st) = &typed {
                    typed_body(ui, &actions, st, &items, &presets, &mut preset_state, &disclosure);
                } else {
                    // A selection of clips of different types asks for one type; an untyped one asks for a type.
                    let prompt = if same_type {
                        tl!("Assign an audio type to the selection:")
                    } else {
                        tl!("The selected clips have different audio types. Assign one type to edit them together.")
                    };
                    Text::new(prompt).shade(Shade::Muted).show(ui);
                    // The four types are the panel's call to action: tall tiles across the panel with their names in
                    // the strong face, as production's type choices.
                    craft::ui::runtime::env::with_env(
                        ui,
                        |overrides| {
                            overrides.values.set(craft::ui::buttons::ControlPlace::CallToAction);
                        },
                        |ui| {
                            for kind in AudioType::ALL {
                                if Button::new(crate::i18n::t(kind.label()).to_string())
                                    .icon(icon(kind))
                                    .sizing(Sizing::FillWidth)
                                    .align(craft::ui::primitives::HAlign::Start)
                                    .automation_key(format!("essentialSound.type.{}", kind.label()))
                                    .show(ui)
                                    .clicked()
                                {
                                    command(&actions, "essentialSound.setType", json!({"type": kind.id()}));
                                }
                            }
                        },
                    );
                }
            }
        });
    app.ui.essential_sound_presets = preset_state;
    app.ui.essential_sound_tab = if next_tab == 0 { "Browse" } else { "Edit" }.to_string();
    app.ui.collapsed_fx = disclosure.collapsed.into_inner();
    app.ui.expanded_fx = disclosure.expanded.into_inner();
    for action in actions.into_inner() {
        let result = match action {
            Action::Command(name, mut params) => {
                if name != "essentialSound.deletePreset" {
                    params["clips"] = json!(clips);
                }
                app.session.execute(name, params).map_err(|e| e.to_string())
            }
            Action::Edit(key, event, value) => edit(app, &clips, &key, &event, value),
            Action::Notice(message) => Err(message),
        };
        if let Err(error) = result {
            app.ui.status = error;
        }
    }
}

fn browse(ui: &mut egui::Ui, actions: &Actions, presets: &[es::Preset], enabled: bool) {
    if !enabled {
        Text::new(tl!("Select audio clips, then click a preset to apply it.")).shade(Shade::Faint).show(ui);
    }
    // Production's types head their presets in emphasised text after the type's glyph, a section gap above each type,
    // the presets' text in line with the heading's (a tree whose top-level leaves keep the icon column), each row the
    // list's width; with no clips the presets stay readable and a click applies nothing (the hint above says why).
    Stack::new().gap(Gap::Section).fill_width().show(ui, |ui, _| {
        for kind in AudioType::ALL {
            let mine: Vec<&es::Preset> = presets.iter().filter(|p| p.kind == kind).collect();
            let names: Vec<String> = mine.iter().map(|p| if p.builtin { crate::i18n::t(&p.name).to_string() } else { p.name.clone() }).collect();
            let heading = crate::i18n::t(kind.label()).to_string();
            let source = BrowseRows { heading: &heading, names: &names };
            let out = List::<u64>::new(heading.clone())
                .tree(true)
                .tree_leaves(TreeLeaves::Aligned)
                .automation_key(format!("essentialSound.browse.{}", kind.label()))
                .show_items(ui, &source, &mut |_, icx| match icx.at {
                    0 => ListRow::new(heading.clone()).icon(icon(kind).into()).section_heading(),
                    at => ListRow::new(names[at - 1].clone()).depth(0).automation_key(format!("essentialSound.browse.{}.{}", kind.label(), mine[at - 1].name)),
                });
            for event in out.events {
                // A click applies the preset it picks (again, on the preset already picked), as Enter does; a key that
                // only moves the lead applies nothing.
                let key = match event {
                    CollectionEvent::Selection { change: SelectionChange::Set(keys), by: LeadSource::Pointer, .. } => keys.last().copied(),
                    CollectionEvent::Selection { change: SelectionChange::Toggle(key), by: LeadSource::Pointer, .. }
                    | CollectionEvent::Picked { key, .. }
                    | CollectionEvent::Activate(key) => Some(key),
                    _ => None,
                };
                if let Some(preset) = key.and_then(|k| usize::try_from(k).ok()).and_then(|at| at.checked_sub(1)).and_then(|at| mine.get(at))
                    && enabled
                {
                    command(actions, "essentialSound.applyPreset", json!({"type": kind.id(), "preset": preset.name}));
                }
            }
        }
    });
}

/// One audio type's browse rows: its heading (a section the keys skip), then its presets' names.
struct BrowseRows<'a> {
    heading: &'a str,
    names: &'a [String],
}

impl DisplayOrder<u64> for BrowseRows<'_> {
    fn len(&self) -> usize {
        self.names.len() + 1
    }

    fn key(&self, at: usize) -> u64 {
        u64::try_from(at).unwrap_or(u64::MAX)
    }

    fn text(&self, at: usize) -> Option<std::borrow::Cow<'_, str>> {
        Some(std::borrow::Cow::Borrowed(if at == 0 { self.heading } else { self.names[at - 1].as_str() }))
    }

    fn is_section(&self, at: usize) -> bool {
        at == 0
    }
}

impl ItemSource<u64> for BrowseRows<'_> {}

fn preset_row(ui: &mut egui::Ui, actions: &Actions, state: &mut PresetState<String>, st: &EssentialSound, presets: &[es::Preset]) {
    let mine: Vec<_> = presets.iter().filter(|p| p.kind == st.kind).collect();
    let rows: Vec<_> =
        mine.iter().map(|p| PresetRow::item(p.name.clone(), if p.builtin { crate::i18n::t(&p.name).to_string() } else { p.name.clone() }, 0)).collect();
    let source = PresetSource::listed(&rows);
    let selected = (!st.preset.is_empty()).then(|| st.preset.clone());
    let picker =
        PresetPicker::new(tl!("Preset"), Bind::given(selected), &source, Bind::bound(state)).field(PickerField::Name).automation_key("essentialSound.preset");
    let events = NamedPresetRow::new(tl!("Preset"), picker)
        .built_in(|name: &String| mine.iter().any(|p| p.name == *name && p.builtin))
        .style(NamedPresetStyle::Icons)
        .layout(FieldLayout::Above)
        .automation_key("essentialSound.preset")
        .show(ui)
        .events;
    for event in events {
        match event {
            NamedPresetEvent::Apply(name) => command(actions, "essentialSound.applyPreset", json!({"preset": name})),
            NamedPresetEvent::Create { name, .. } => command(actions, "essentialSound.savePreset", json!({"name": name})),
            NamedPresetEvent::Delete(name) => command(actions, "essentialSound.deletePreset", json!({"name": name, "type": st.kind.id()})),
            NamedPresetEvent::Rename { .. } => actions.borrow_mut().push(Action::Notice(tl!("Presets can't be renamed here.").to_string())),
            _ => {}
        }
    }
}

/// The sections whose open state differs from their default: collapsed ones that open by default, and expanded ones
/// that start closed.
struct Disclosure {
    collapsed: RefCell<Vec<String>>,
    expanded: RefCell<Vec<String>>,
}

fn typed_body(
    ui: &mut egui::Ui,
    actions: &Actions,
    st: &EssentialSound,
    items: &[TrackItem],
    presets: &[es::Preset],
    state: &mut PresetState<String>,
    disclosure: &Disclosure,
) {
    let Disclosure { collapsed, expanded } = disclosure;
    // The type and Clear Audio Type share one row, the button at its end, as production lays them out.
    Row::new().fill_width().align(RowAlign::SpaceBetween).show(ui, |ui, _| {
        TitleRow::new(crate::i18n::t(st.kind.label()).to_string()).icon(icon(st.kind).into()).fill(false).show(ui);
        if Button::new(tl!("Clear Audio Type")).automation_key("essentialSound.clearType").show(ui).clicked() {
            command(actions, "essentialSound.clearType", json!({}));
        }
    });
    preset_row(ui, actions, state, st, presets);
    for sec in st.kind.sections() {
        let state_key = format!("essentialSound:{}", sec.label());
        let default_open = !matches!(sec, Section::Loudness | Section::Pan | Section::Duration);
        let mut open = if default_open { !collapsed.borrow().contains(&state_key) } else { expanded.borrow().contains(&state_key) };
        let was_open = open;
        let enabled = sec.key().and_then(|key| st.get(key)).and_then(|v| v.as_bool());
        // Production's sound sections are panel sections under a rule, taller than its section buttons.
        let mut section = UiSection::new(crate::i18n::t(sec.label()).to_string())
            .strength(craft::ui::sections::HeaderStrength::Strong)
            .open(Bind::bound(&mut open))
            .automation_key(format!("essentialSound.section.{}", sec.label()));
        if let (Some(on), Some(key)) = (enabled, sec.key()) {
            section = section.controls(move |ui, _| {
                // The section's heading is the switch's visible label: the switch names itself without showing it again.
                let shown = Field::new(crate::i18n::t(sec.label()).to_string())
                    .side(SideLabel::new().kind(LabelKind::Hidden))
                    .sizing(Sizing::Content)
                    .show(ui, |ui, _| Switch::new(Bind::given(on)).automation_key(format!("essentialSound.section.{}.toggle", sec.label())).show(ui).events);
                if let Some(events) = shown.inner {
                    edits(actions, key, events, 1.0);
                }
            });
        }
        section.show(ui, |ui, _| {
            let on = enabled.unwrap_or(true);
            match sec {
                Section::Loudness => loudness(ui, actions, st, items, on),
                Section::Repair => {
                    slot(ui, actions, tl!("Reduce Noise"), "repair.noise", st.repair.noise, on);
                    slot(ui, actions, tl!("Reduce Rumble"), "repair.rumble", st.repair.rumble, on);
                    slot(ui, actions, tl!("DeHum"), "repair.dehum", st.repair.dehum, on);
                    let entries = [Entry::new(50, "50 Hz"), Entry::new(60, "60 Hz")];
                    choice(ui, actions, "repair.humHz", st.repair.hum_hz, &entries, on && st.repair.dehum.on);
                    slot(ui, actions, tl!("DeEss"), "repair.deess", st.repair.deess, on);
                    slot(ui, actions, tl!("Reduce Reverb"), "repair.reverb", st.repair.reverb, on);
                }
                Section::Clarity => {
                    slot(ui, actions, tl!("Dynamics"), "clarity.dynamics", st.clarity.dynamics, on);
                    switch(ui, actions, tl!("EQ"), "clarity.eq.on", st.clarity.eq.on, on);
                    let names: Vec<_> = es::EQ_PRESETS.iter().map(|p| p.name).collect();
                    pick(ui, actions, "clarity.eqPreset", &st.clarity.eq_preset, &names, on && st.clarity.eq.on);
                    slider(ui, actions, tl!("Amount"), "clarity.eq.amount", st.clarity.eq.amount, Shown::plain(0.0..=10.0), on && st.clarity.eq.on);
                    switch(ui, actions, tl!("Enhance Speech"), "clarity.enhance.on", st.clarity.enhance.on, on);
                    let entries = [Entry::new(0, tl!("Low Tone")), Entry::new(1, tl!("High Tone"))];
                    choice(ui, actions, "clarity.enhanceTone", st.clarity.enhance_tone, &entries, on && st.clarity.enhance.on);
                    slider(ui, actions, tl!("Mix"), "clarity.enhance.amount", st.clarity.enhance.amount, Shown::plain(0.0..=10.0), on && st.clarity.enhance.on);
                }
                Section::Creative => {
                    switch(ui, actions, tl!("Reverb"), "creative.reverb.on", st.creative.reverb.on, on);
                    let names: Vec<_> = es::REVERB_PRESETS.iter().map(|p| p.name).collect();
                    pick(ui, actions, "creative.reverbPreset", &st.creative.reverb_preset, &names, on && st.creative.reverb.on);
                    slider(
                        ui,
                        actions,
                        tl!("Amount"),
                        "creative.reverb.amount",
                        st.creative.reverb.amount,
                        Shown::plain(0.0..=10.0),
                        on && st.creative.reverb.on,
                    );
                    if st.kind == AudioType::Ambience {
                        slot(ui, actions, tl!("Stereo Width"), "creative.width", st.creative.width, on);
                    }
                }
                Section::Ducking => ducking(ui, actions, st, on),
                Section::Duration => {
                    Text::new(tl!("Remixing music to a target duration is not available yet. Trim the clip and add a crossfade instead."))
                        .shade(Shade::Muted)
                        .show(ui);
                }
                Section::Pan => slider(ui, actions, tl!("Pan"), "pan.value", st.pan.value, Shown::plain(-100.0..=100.0), on),
            }
        });
        if open != was_open {
            collapsed.borrow_mut().retain(|key| key != &state_key);
            expanded.borrow_mut().retain(|key| key != &state_key);
            if open {
                expanded.borrow_mut().push(state_key);
            } else {
                collapsed.borrow_mut().push(state_key);
            }
        }
    }
}

fn loudness(ui: &mut egui::Ui, actions: &Actions, st: &EssentialSound, items: &[TrackItem], enabled: bool) {
    if Button::new(tl!("Auto-Match")).enabled(enabled).automation_key("essentialSound.autoMatch").show(ui).clicked() {
        command(actions, "essentialSound.autoMatch", json!({}));
    }
    let text = match (st.loudness.measured_lufs, st.loudness.target_lufs) {
        (Some(measured), Some(target)) => format!("{measured:.1} → {target:.1} LUFS ({:+.1} dB)", st.loudness.gain_db),
        _ => tl!("Not matched yet").to_string(),
    };
    Text::new(text).shade(Shade::Muted).show(ui);
    if items.len() > 1 {
        Text::new(tlf!("Matches each of the {n} clips on its own.", n = items.len())).shade(Shade::Faint).show(ui);
    }
}

fn ducking(ui: &mut egui::Ui, actions: &Actions, st: &EssentialSound, enabled: bool) {
    Text::new(tl!("Duck against:")).shade(Shade::Muted).show(ui);
    Row::new().wrap(true).show(ui, |ui, _| {
        for kind in AudioType::ALL {
            let selected = st.ducking.against.contains(&kind);
            let out = ToggleButton::new(crate::i18n::t(kind.label()).to_string(), Bind::given(selected))
                .icon(icon(kind))
                .icon_only()
                .enabled(enabled)
                .automation_key(format!("essentialSound.ducking.against.{}", kind.label()))
                .show(ui);
            for event in out.edit.events {
                if let Some(value) = event.value() {
                    let mut against = st.ducking.against.clone();
                    against.retain(|k| *k != kind);
                    if *value {
                        against.push(kind);
                    }
                    let mapped = event.map(|_| json!(against));
                    let value = mapped.value().cloned().unwrap_or(Value::Null);
                    actions.borrow_mut().push(Action::Edit("ducking.against".into(), mapped, value));
                }
            }
        }
        // Production's Untagged is bare text at rest, as the type glyphs beside it.
        let out = ToggleButton::new(tl!("Untagged"), Bind::given(st.ducking.against_untyped))
            .variant(craft::theme::Variant::GHOST)
            .enabled(enabled)
            .automation_key("essentialSound.ducking.against.Untagged")
            .show(ui);
        edits(actions, "ducking.againstUntyped", out.edit.events, 1.0);
    });
    slider(ui, actions, tl!("Sensitivity"), "ducking.sensitivity", st.ducking.sensitivity, Shown::plain(0.0..=10.0), enabled);
    let decibels = Shown { range: -40.0..=0.0, scale: 1.0, unit: Some(Unit::Kind(UnitKind::Decibels)), step: 0.1 };
    slider(ui, actions, tl!("Reduce By"), "ducking.reduceDb", st.ducking.reduce_db, decibels, enabled);
    // Fades are stored in hundredths of a second, so they move in tens of milliseconds.
    let milliseconds = Shown { range: 0.0..=5000.0, scale: 0.001, unit: Some(Unit::Text("ms")), step: 10.0 };
    slider(ui, actions, tl!("Fades"), "ducking.fadeS", st.ducking.fade_s * 1000.0, milliseconds, enabled);
    if Button::new(tl!("Generate Keyframes")).enabled(enabled).automation_key("essentialSound.generateDucking").show(ui).clicked() {
        command(actions, "essentialSound.generateDucking", json!({}));
    }
}

/// The Clip Volume row (switch and value), its slider under it, and the Mute switch below, as production stacks them:
/// across the footer's width from its start edge, the slider as wide as the panel and the value at the row's end.
fn footer(ui: &mut egui::Ui, actions: &Actions, st: &EssentialSound) {
    Stack::new().fill_width().show(ui, |ui, _| {
        Row::new().fill_width().align(RowAlign::SpaceBetween).show(ui, |ui, _| {
            switch(ui, actions, tl!("Clip Volume"), "volume.on", st.volume.on, true);
            let field = NumberField::new(tl!("Clip Volume"), Bind::given(Some(st.volume.level_db)))
                .look(FieldLook::Inline)
                .unit_kind(UnitKind::Decibels)
                .range(-24.0..=15.0)
                .step(0.1)
                // Production showed the level in the value colour with Clip Volume off too; it takes no edit then.
                .read_only(!st.volume.on)
                .automation_key("essentialSound.volume.levelDb.value")
                .show(ui);
            edits(actions, "volume.levelDb", field.edit.events.into_iter().filter_map(|event| event.filter_map(|value| value)), 1.0);
        });
        let track = Slider::new(Bind::given(st.volume.level_db), -24.0..=15.0)
            .label(tl!("Clip Volume"))
            .step(0.1)
            .sizing(Sizing::FillWidth)
            .enabled(st.volume.on)
            .automation_key("essentialSound.volume.levelDb")
            .show(ui);
        edits(actions, "volume.levelDb", track.events, 1.0);
        switch(ui, actions, tl!("Mute"), "mute", st.mute, true);
    });
}

#[cfg(test)]
mod tests {
    use craft::behavior::GestureId;

    use super::*;

    /// The selection can move on while a control is held (Selection Follows Playhead, in playback): letting go of it
    /// writes nothing to the clips selected by then.
    #[test]
    fn letting_go_of_a_control_does_not_reach_the_clips_selected_since() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let track = &session.active_sequence().unwrap().audio_tracks[0];
        let (held, next) = (track.items[0].id, track.items[1].id);
        session.execute("essentialSound.setType", json!({"clips": [held.0, next.0], "type": "dialogue"})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        let sound = |app: &FilmcraftApp, clip| app.session.active_sequence().unwrap().find_item(clip).unwrap().1.essential.clone();
        let (before, steps) = (sound(&app, next), app.session.history.undo.len());
        let id = GestureId::new(1);
        edit(&mut app, &[held.0], "volume.levelDb", &EditEvent::begin(id, Mixed::Same(json!(0.0)), "Volume".into(), None), json!(0.0)).unwrap();
        edit(&mut app, &[held.0], "volume.levelDb", &EditEvent::update(id, json!(-6.0)), json!(-6.0)).unwrap();
        assert_ne!(sound(&app, held), before, "the setting took nothing");
        edit(&mut app, &[next.0], "volume.levelDb", &EditEvent::commit(id, Mixed::Same(json!(0.0)), json!(-6.0)), json!(-6.0)).unwrap();
        assert_eq!(sound(&app, next), before);
        assert_eq!(app.session.history.undo.len(), steps + 1);
        assert!(app.edit_marks.is_empty());
    }
}
