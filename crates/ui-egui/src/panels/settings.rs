//! The Settings window (app menu ▸ Settings ▸ `<category>`; Edit ▸ Preferences in the in-window
//! menu bar; General is Cmd+,): the framework's [`PreferencesWindow`] over the engine's field
//! schema ([`filmcraft_engine::settings::categories`]). Edits go to a draft (`UiState::settings`,
//! serde so `ui.inspect` / `ui.set` reach it) and are applied with `prefs.set` on OK. The window is
//! laid out as production's dialog ([`PreferencesLayout::ClassicFooter`]): the framed category list, framed
//! groups, no search field, Help / Reset… / Cancel / OK across the foot.
//!
//! Automation ids: `settings.help`, `settings.reset`, `settings.cancel` and `settings.ok` are the
//! window's footer buttons; controls of custom rows are keyed
//! `settings.<key>` (`settings.<key>.browse` for folder fields, `settings.labels.colors.<label>.name`
//! and `.color`, `settings.mediaCache.clean`).

use craft::behavior::ColumnWidth;
use craft::font_catalog::Catalog;
use craft::font_manager::picker::FontPicker;
use craft::host::{PickRequest, Picked};
use craft::theme::{AppId, Mode, ModeChoice, Rgba, Srgba, ThemeId};
use craft::theme_store::ui::AppearancePage;
use craft::theme_store::{Scope, SelectionChange};
use craft::ui::buttons::Button;
#[cfg(not(target_arch = "wasm32"))]
use craft::ui::choice::Checkbox;
use craft::ui::choice::Swatch;
use craft::ui::contract::{Bind, Entry, FieldLayout, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Text;
use craft::ui::layout_components::Grid;
use craft::ui::menu::MenuItem;
use craft::ui::patterns::form_dialogs::PathRow;
use craft::ui::patterns::preferences::{
    GroupSpec, PageArrangement, PageSpec, PrefValue, PreferencesDraft, PreferencesLayout, PreferencesModel, PreferencesState, PreferencesWindow, RowKind,
    RowSpec, UnitChoice,
};
use craft::ui::patterns::presets::{
    NameCheck, NamedPresetEvent, NamedPresetRow, NamedPresetStyle, PickerField, PresetError, PresetExport, PresetFileRequest, PresetFiles, PresetPicker,
    PresetRow, PresetSource,
};
use craft::ui::runtime::env::Label as UiLabel;
use craft::ui::runtime::open::{OpenRequest, request_open};
use craft::ui::runtime::requests::ColorRequest;
use craft::ui::text::TextField;
use egui::Ui;
use filmcraft_engine::settings::{self, Category, Field, Kind, Row};
use filmcraft_project::Label;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{AudioDevices, Dialog, FilmcraftApp, appearance};

/// The open window: current page and the preferences being edited (the whole preferences
/// document, as `prefs.get` returns it).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SettingsDraft {
    pub page: String,
    pub values: Value,
    /// Result of the last button (Delete… media cache) or of a preset action.
    #[serde(default)]
    pub message: String,
    /// `mediaCache.info` while the Media Cache page is shown.
    #[serde(default)]
    pub cache_info: Value,
    /// The chosen speech model's state on disk while the Media Analysis page is shown (G19).
    #[serde(default)]
    pub speech_model_info: Value,
    /// Audio devices reported by the platform (Audio Hardware page).
    #[serde(default)]
    pub devices: Option<AudioDevices>,
    /// Label color presets found when the Labels page was shown (the built-in one first).
    #[serde(default)]
    pub label_presets: Option<Vec<settings::LabelPreset>>,
    /// Control (injected) input changed Settings › AI Integrations in this window: an agent or a
    /// script, not the person. OK then saves everything else and puts those values back.
    #[serde(default)]
    pub agents_by_control: bool,
    /// The startup scan's value in the draft was last set by control input (an edit of it, or a
    /// reset of its page), not by the person: OK then saves everything else and turns it off again
    /// ([`person_only_scan_at_startup`]). The person's own edit of it clears this.
    #[serde(default)]
    pub scan_at_startup_by_control: bool,
    /// The last OK's save failed: the session already holds those values, so the next OK writes the
    /// preferences again even when the draft no longer differs from them.
    #[serde(default)]
    pub save_pending: bool,
    /// The Appearance page's edit of the suite selection; `apply` hands it to the suite client.
    #[serde(skip)]
    pub selection: SelectionChange,
    /// What the window keeps between passes (search text, page scroll, the footer error).
    #[serde(skip)]
    pub window: PreferencesState,
    /// The colour dialog the window or a swatch opened, until it answers.
    #[serde(skip)]
    pub picking: Option<ColorPick>,
    /// The Label Color Presets picker's state.
    #[serde(skip)]
    pub presets_state: craft::ui::patterns::presets::PresetState<String>,
}

/// The colour dialog a Preferences swatch opened: what it was asked for and the colour being edited.
#[derive(Clone, Debug)]
pub struct ColorPick {
    request: ColorRequest,
    value: craft::color_ui::ui::PickedColor,
}

impl ColorPick {
    /// The dialog for `request`, opening on its colour (black for a request with none).
    fn new(request: ColorRequest) -> Self {
        let value = craft::color_ui::ui::PickedColor::rgb(request.color.unwrap_or(Srgba::BLACK));
        ColorPick { request, value }
    }
}

/// The Help page of the Settings window.
fn help_url() -> String {
    format!("{}/blob/main/docs/project-files.md#settings", crate::links::GITHUB)
}

/// Keys the Appearance page draws itself (the suite's mode, themes, favourites and contrast).
const APPEARANCE_KEYS: &[&str] = &[
    "appearance.appearanceMode",
    "appearance.lightTheme",
    "appearance.darkTheme",
    "appearance.colorTheme",
    "appearance.favoriteThemes",
    "appearance.accessibleContrast",
    // Motion is the suite's choice, edited on the Appearance page.
    "appearance.animations",
];

/// Open the dialog on a category page.
pub fn open(app: &mut FilmcraftApp, page: &str) -> Result<Value, String> {
    let cat = settings::category(page).ok_or_else(|| format!("unknown settings category `{page}`"))?;
    app.ui.settings = Some(SettingsDraft { page: cat.id.into(), values: app.session.prefs.to_value(), ..Default::default() });
    app.dialog = Some(Dialog::Preferences);
    Ok(json!({"dialog": "settings", "page": cat.id}))
}

/// `app.settings.<category>` (and the older `app.preferences[.autoSave]` ids).
pub fn route(app: &mut FilmcraftApp, id: &str) -> Option<Result<Value, String>> {
    if let Some(page) = id.strip_prefix("app.settings.") {
        return Some(open(app, page));
    }
    match id {
        "app.settings" => Some(open(app, "general")),
        "app.preferences" | "app.preferences.autoSave" => Some(open(app, "autoSave")),
        _ => None,
    }
}

fn mode_choice(mode: Mode) -> ModeChoice {
    if mode == Mode::Light { ModeChoice::Light } else { ModeChoice::Dark }
}

/// Choose a theme from View ▸ Appearance or `ui.set`: the suite's mode becomes the theme's and the theme fills that
/// mode's slot. `saved` is a saved theme name (`darkest`, `dark`, `light`).
pub fn set_theme(app: &mut FilmcraftApp, ctx: &egui::Context, saved: &str) {
    let (id, mode) = appearance::theme_for(saved);
    let slot = if mode == Mode::Light { SelectionChange::theme_light(id) } else { SelectionChange::theme_dark(id) };
    app.theme.change(Scope::Suite, SelectionChange::mode(mode_choice(mode)).then(slot));
    ctx.request_repaint();
}

/// The header's appearance button and View ▸ Appearance ▸ Next Appearance Mode: System, Light, Dark,
/// then System again. The light and dark theme choices are kept.
pub fn cycle_appearance(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let next = match app.theme.shown(&Scope::Suite).mode {
        Some(ModeChoice::Light) => ModeChoice::Dark,
        Some(ModeChoice::Dark) => ModeChoice::System,
        _ => ModeChoice::Light,
    };
    set_mode(app, ctx, next);
}

/// Shows the light or dark mode, or follows the system; the light and dark theme choices are kept.
pub fn set_mode(app: &mut FilmcraftApp, ctx: &egui::Context, mode: ModeChoice) {
    app.theme.change(Scope::Suite, SelectionChange::mode(mode));
    ctx.request_repaint();
}

/// The favourite themes as a context menu, in a stable light-then-dark order.
pub fn appearance_context_menu(app: &mut FilmcraftApp, ui: &mut Ui) {
    if MenuItem::new(tl!("Appearance Settings…")).show(ui).ran
        && let Err(error) = open(app, "appearance")
    {
        app.ui.status = error;
    }
    let favorites = app.session.prefs.appearance.favorite_themes.clone();
    let shown = appearance::fixed_theme(&app.theme.shown(&Scope::Suite));
    for options in [settings::LIGHT_THEMES, settings::DARK_THEMES] {
        let group: Vec<_> = options.iter().filter(|(id, _)| favorites.iter().any(|saved| saved == id)).collect();
        if !group.is_empty() {
            crate::menus::menu_divider(ui);
        }
        for (id, label) in group {
            let selected = shown == Some(appearance::theme_for(id));
            if MenuItem::new(crate::i18n::I18N.t(crate::i18n::lang(), label)).check(selected).show(ui).ran {
                set_theme(app, ui.ctx(), id);
            }
        }
    }
}

/// Patch the open dialog's draft (`ui.set {"settings": {"page": "trim", "values": {key: value}}}`).
pub fn patch(app: &mut FilmcraftApp, p: &Value) -> Result<(), String> {
    let d = app.ui.settings.as_mut().ok_or("the Settings dialog is not open")?;
    // Settings › AI Integrations names the folders agents may use: control input doesn't fill it in
    // for the person's next OK (`person_only_agent_settings` covers clicks and typing). The check reads
    // the pointer each key writes, so `integrations/readRoot` is refused like `integrations.readRoot`.
    if let Some(m) = p.get("values").and_then(Value::as_object)
        && m.keys().any(|k| ptr(k).split('/').nth(1) == Some(AGENTS))
    {
        return Err(tl!("Only you can change AI Integrations: control input can't set its values.").to_string());
    }
    if let Some(m) = p.get("values").and_then(Value::as_object)
        && m.iter().any(|(k, v)| (ptr(k) == ptr(SCAN_AT_STARTUP) && v != &json!(false)) || ptr(k) == "/plugins")
    {
        return Err(tl!("Only you can turn on the startup plug-in scan: control input can't set it.").to_string());
    }
    if let Some(page) = p.get("page").and_then(Value::as_str) {
        d.page = settings::category(page).ok_or_else(|| format!("unknown settings category `{page}`"))?.id.into();
    }
    if let Some(m) = p.get("values").and_then(Value::as_object) {
        for (k, v) in m {
            let slot = d.values.pointer_mut(&ptr(k)).ok_or_else(|| format!("unknown preference `{k}`"))?;
            *slot = v.clone();
        }
    }
    Ok(())
}

fn ptr(key: &str) -> String {
    format!("/{}", key.replace('.', "/"))
}

fn get<'a>(v: &'a Value, key: &str) -> &'a Value {
    v.pointer(&ptr(key)).unwrap_or(&Value::Null)
}

fn put(v: &mut Value, key: &str, x: Value) {
    if let Some(s) = v.pointer_mut(&ptr(key)) {
        *s = x;
    }
}

/// Leaf values of `new` that differ from `old`, as dotted keys.
fn diff(prefix: &str, old: &Value, new: &Value, out: &mut Map<String, Value>) {
    match (old, new) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, nv) in b {
                let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                diff(&key, a.get(k).unwrap_or(&Value::Null), nv, out);
            }
        }
        _ if old != new && !prefix.is_empty() => {
            out.insert(prefix.to_string(), new.clone());
        }
        _ => {}
    }
}

fn choice_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

pub(crate) fn mb(bytes: u64) -> String {
    if bytes >= 1 << 30 { format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64) } else { format!("{:.1} MB", bytes as f64 / (1u64 << 20) as f64) }
}

fn t(text: &str) -> &str {
    crate::i18n::I18N.t(crate::i18n::lang(), text)
}

fn text_line(ui: &mut Ui, text: &str) {
    Text::new(UiLabel::from(text.to_string())).show(ui);
}

/// The command of the `Row::Button` with this id.
fn button_row(id: &str) -> Option<(&'static str, &'static str)> {
    fn find(rows: &'static [Row], id: &str) -> Option<(&'static str, &'static str)> {
        rows.iter().find_map(|row| match row {
            Row::Button { id: b, label, command } if *b == id => Some((*label, *command)),
            Row::Group(_, inner) => find(inner, id),
            _ => None,
        })
    }
    settings::categories().iter().find_map(|c| find(c.rows, id))
}

/// The settings as the framework's preferences window edits them: rows from the engine's schema over the draft, with
/// the pages' custom parts drawn here.
pub struct SettingsModel<'a> {
    app: &'a mut FilmcraftApp,
    ctx: egui::Context,
    draft: SettingsDraft,
    /// `(label name, shown name, colour in the draft)` of every label, for the Label rows.
    label_options: Vec<(String, String, Rgba)>,
}

impl<'a> SettingsModel<'a> {
    fn new(app: &'a mut FilmcraftApp, ctx: egui::Context, mut draft: SettingsDraft) -> Self {
        if draft.devices.is_none() {
            draft.devices = Some(app.audio.as_ref().map(|a| a.devices()).unwrap_or_default());
        }
        if draft.label_presets.is_none() {
            draft.label_presets = Some(app.session.label_presets().into_iter().map(|(p, _)| p).collect());
        }
        let drafted: settings::LabelPrefs = serde_json::from_value(get(&draft.values, "labels").clone()).unwrap_or_default();
        let label_options = Label::ALL
            .iter()
            .map(|l| (l.name().to_string(), app.session.prefs.labels.name(*l), crate::panels::labels::rgba(&drafted, *l, None).into()))
            .collect();
        Self { app, ctx, draft, label_options }
    }

    fn push_row<'s>(&'s self, row: &'static Row, out: &mut Vec<RowSpec<'s>>) {
        match row {
            Row::Field(f) => self.push_field(f, out),
            Row::Group(_, inner) => inner.iter().for_each(|r| self.push_row(r, out)),
            Row::Note(text) => out.push(RowSpec::new(text, "", RowKind::CustomRows)),
            Row::Button { id, .. } => out.push(RowSpec::new(id, "", RowKind::CustomRows)),
            Row::Custom(name) => out.push(RowSpec::new(name, "", RowKind::CustomRows)),
        }
    }

    /// The option whose value is the number `cur` (a numeric choice keeps its options' text).
    fn choice_value<'s>(cur: &'s Value, opts: &'static [(&'static str, &'static str)]) -> &'s str {
        match cur {
            Value::String(s) => s,
            Value::Number(n) => {
                let text = n.to_string();
                opts.iter().find(|(v, _)| *v == text).map_or("", |(v, _)| v)
            }
            _ => "",
        }
    }

    fn push_field<'s>(&'s self, f: &'static Field, out: &mut Vec<RowSpec<'s>>) {
        if APPEARANCE_KEYS.contains(&f.key) {
            return;
        }
        let values = &self.draft.values;
        let cur = get(values, f.key);
        let enabled = !f.unavailable && f.enabled_by.is_none_or(|k| get(values, k).as_bool().unwrap_or(true));
        let label = t(f.label);
        let with_unit = |kind: RowKind<'s>, unit: &'static str| if unit.is_empty() { kind } else { kind.unit_text(t(unit)) };
        let kind = match f.kind {
            Kind::Bool => RowKind::Bool(cur.as_bool().unwrap_or(false)),
            Kind::Int { min, max, unit } => with_unit(RowKind::int(cur.as_i64().unwrap_or(min as i64), (min as i64)..=(max as i64)), unit),
            Kind::Float { min, max, decimals, unit } => with_unit(RowKind::float(cur.as_f64().unwrap_or(min), min..=max, decimals as u8), unit),
            Kind::Duration { unit_key } => {
                let unit = get(values, unit_key).as_str().unwrap_or("seconds");
                let (range, decimals) = if unit == "frames" { (1.0..=100_000.0, 0) } else { (0.01..=3600.0, 2) };
                // The unit's drop-down follows the number on its line, as production's.
                let options = settings::DURATION_UNITS.iter().map(|(v, l)| Entry::new(*v, t(l).to_string())).collect();
                let kind = RowKind::float(cur.as_f64().unwrap_or(1.0), range, decimals).unit_choice(UnitChoice::new(unit_key, unit, options));
                out.push(RowSpec::new(f.key, label, kind).enabled(enabled));
                return;
            }
            Kind::Choice(opts) => {
                let options = opts.iter().map(|(v, l)| Entry::new(*v, t(l).to_string())).collect();
                RowKind::choice(Self::choice_value(cur, opts), options)
            }
            Kind::Device(list) => {
                let devices = self.draft.devices.clone().unwrap_or_default();
                let names = match list {
                    settings::DeviceList::Hosts => devices.hosts,
                    settings::DeviceList::Inputs => devices.inputs,
                    settings::DeviceList::Outputs => devices.outputs,
                };
                let _ = names;
                let names: &[String] = match (list, self.draft.devices.as_ref()) {
                    (settings::DeviceList::Hosts, Some(d)) => &d.hosts,
                    (settings::DeviceList::Inputs, Some(d)) => &d.inputs,
                    (settings::DeviceList::Outputs, Some(d)) => &d.outputs,
                    _ => &[],
                };
                let mut options = vec![Entry::new("", tl!("System Default").to_string())];
                options.extend(names.iter().map(|n| Entry::new(n.as_str(), n.clone())));
                RowKind::choice(cur.as_str().unwrap_or(""), options)
            }
            Kind::Label => {
                // A choice among the label colours: each label's swatch before its name, as production's chip.
                let options = self.label_options.iter().map(|(name, shown, _)| Entry::new(name.as_str(), shown.clone())).collect();
                let colors = self.label_options.iter().map(|(name, _, color)| (name.as_str(), *color)).collect();
                RowKind::choice(cur.as_str().unwrap_or(""), options).colors(colors)
            }
            Kind::Text => RowKind::Text(cur.as_str().unwrap_or("")),
            Kind::Font | Kind::Path => RowKind::Custom,
            Kind::Color => RowKind::Color(Srgba::from_hex(cur.as_str().unwrap_or("")).unwrap_or_else(|| Srgba::rgb(0.5, 0.5, 0.5)).into()),
        };
        let mut row = RowSpec::new(f.key, label, kind).enabled(enabled);
        if f.unavailable {
            row = row.help(tl!("This preference is not available yet."));
        }
        out.push(row);
    }

    fn page<'s>(&'s self, c: &'static Category) -> PageSpec<'s> {
        let mut groups = Vec::new();
        let mut loose = Vec::new();
        for row in c.rows {
            if let Row::Group(title, inner) = row {
                if !loose.is_empty() {
                    groups.push(GroupSpec::new(None, std::mem::take(&mut loose)));
                }
                let mut rows = Vec::new();
                inner.iter().for_each(|r| self.push_row(r, &mut rows));
                groups.push(GroupSpec::new(Some(t(title)), rows));
            } else {
                self.push_row(row, &mut loose);
            }
        }
        if !loose.is_empty() {
            groups.push(GroupSpec::new(None, loose));
        }
        let arrangement = match c.columns {
            settings::Columns::Stacked => PageArrangement::Stacked,
            settings::Columns::Two => PageArrangement::Two,
        };
        let mut page = PageSpec::new(c.id, t(c.title), Vec::new()).arrangement(arrangement);
        page.groups = groups;
        page
    }

    /// Writes `value` at `key`, in the shape the schema stores it.
    fn store(&mut self, key: &str, value: PrefValue) {
        // where the value now comes from: control input marks it, the person's own edit clears it
        if key == SCAN_AT_STARTUP {
            self.draft.scan_at_startup_by_control = self.app.synthetic_pass;
        }
        let current = get(&self.draft.values, key);
        let frames = |values: &Value| match settings::field(key).map(|f| f.kind) {
            Some(Kind::Duration { unit_key }) => get(values, unit_key).as_str() == Some("frames"),
            _ => false,
        };
        let stored = match value {
            PrefValue::Bool(b) => json!(b),
            PrefValue::Int(i) => json!(i),
            PrefValue::Float(x) if frames(&self.draft.values) => json!(x.round()),
            PrefValue::Float(x) => json!(x),
            PrefValue::Choice(s) if current.is_number() => s.parse::<u64>().map(Value::from).unwrap_or(json!(s)),
            PrefValue::Choice(s) | PrefValue::Text(s) => json!(s),
            PrefValue::Color(c) => json!(Srgba::from(c).to_hex()),
            _ => return,
        };
        put(&mut self.draft.values, key, stored);
    }

    fn label_colors(&mut self, ui: &mut Ui) -> bool {
        let mut changed = false;
        let prefs: settings::LabelPrefs = serde_json::from_value(get(&self.draft.values, "labels").clone()).unwrap_or_default();
        // Each label's name field, then its swatch.
        const COLUMNS: &[ColumnWidth] = &[ColumnWidth::Content, ColumnWidth::Content];
        Grid::new(COLUMNS).show(ui, |ui, _| {
            for l in Label::ALL.iter() {
                let id = settings::label_id(*l);
                let nk = format!("labels.colors.{id}.name");
                let ck = format!("labels.colors.{id}.color");
                let name = choice_text(get(&self.draft.values, &nk));
                let typed = TextField::new(UiLabel::from(format!("{} name", l.name())), Bind::given(name))
                    .automation_key(format!("settings.{nk}"))
                    .show(ui)
                    .value()
                    .cloned();
                if let Some(name) = typed {
                    put(&mut self.draft.values, &nk, json!(name));
                    changed = true;
                }
                let color = crate::panels::labels::rgba(&prefs, *l, None);
                let swatch = Swatch::new(UiLabel::from(l.name().to_string()), color).picker(ck.clone()).automation_key(format!("settings.{ck}")).show(ui);
                if let Some(request) = swatch.pick_color {
                    self.draft.picking = Some(ColorPick::new(request));
                }
            }
        });
        changed
    }

    fn apply_preset(draft: &mut SettingsDraft, preset: &settings::LabelPreset) {
        let mut labels: settings::LabelPrefs = serde_json::from_value(get(&draft.values, "labels").clone()).unwrap_or_default();
        preset.apply(&mut labels);
        if let Ok(v) = serde_json::to_value(&labels) {
            put(&mut draft.values, "labels", v);
        }
    }

    /// Label Color Presets: choosing a preset or a file entry edits the draft (OK applies it, Cancel drops it);
    /// Delete and saving a file act on the files at once.
    fn label_presets(&mut self, ui: &mut Ui) -> bool {
        let labels: settings::LabelPrefs = serde_json::from_value(get(&self.draft.values, "labels").clone()).unwrap_or_default();
        let presets = self.draft.label_presets.clone().unwrap_or_default();
        let selected = presets.iter().find(|p| p.name == labels.preset);
        let modified = selected.is_some_and(|p| !p.matches(&labels));
        let held = selected.map(|p| p.name.clone());
        let rows: Vec<PresetRow<String>> = presets
            .iter()
            .map(|p| {
                let shown = if modified && p.name == labels.preset { tlf!("{name} (Modified)", name = p.name.clone()) } else { p.name.clone() };
                PresetRow::item(p.name.clone(), shown, 0)
            })
            .collect();
        let source = PresetSource::listed(&rows);
        let name = tl!("Label Color Presets");
        let picker = PresetPicker::new(UiLabel::from(name.to_string()), Bind::given(held), &source, Bind::bound(&mut self.draft.presets_state))
            .field(PickerField::Name)
            // As wide as its names, so the five buttons after it keep the row's line, as production's.
            .face_sizing(craft::ui::contract::Sizing::Content);
        let export_labels = labels.clone();
        // The export bytes are empty: the file is written by `LabelPreset::export` once the pick answers.
        let files = PresetFiles::new("labelPresets", name, &["json"]).replace(false).reveal_folder(true).export(move |key: Option<&String>| {
            let stem = key.cloned().unwrap_or_else(|| export_labels.preset.clone());
            Some(PresetExport::new(format!("{stem}.json"), Vec::new()))
        });
        // The New prompt refuses a name the presets folder can't take: blank, taken (a built-in's included), or unsafe.
        let taken = &presets;
        let refuses = move |typed: &str| {
            settings::label_preset_name_error(typed, taken.iter().map(|p| p.name.as_str())).map(|error| match error {
                settings::LabelPresetNameError::Empty => PresetError::EmptyName,
                settings::LabelPresetNameError::Taken => PresetError::NameTaken,
                settings::LabelPresetNameError::Invalid => PresetError::InvalidName,
            })
        };
        let events = NamedPresetRow::new(UiLabel::from(name.to_string()), picker)
            .check_name(NameCheck::of_host(&refuses))
            .built_in(|key: &String| settings::is_builtin_label_preset(key))
            .files(&files)
            .style(NamedPresetStyle::Icons)
            // The group's title on the frame names the row, so the picker shows no label beside it.
            .layout(FieldLayout::Inside)
            .automation_key("settings.labelPresets")
            .show(ui)
            .events;
        let mut changed = false;
        for event in events {
            changed = true;
            match event {
                NamedPresetEvent::Apply(name) => {
                    if let Some(p) = presets.iter().find(|p| p.name == name) {
                        Self::apply_preset(&mut self.draft, p);
                    }
                }
                NamedPresetEvent::Create { name, .. } => self.create_preset(&name, &labels),
                NamedPresetEvent::Rename { .. } => self.draft.message = tl!("Presets can't be renamed here.").to_string(),
                NamedPresetEvent::Delete(name) => {
                    self.draft.label_presets = None;
                    self.draft.message = match self.app.session.delete_label_preset(&name) {
                        Ok(()) => {
                            put(&mut self.draft.values, "labels.preset", json!(settings::DEFAULT_LABEL_PRESET));
                            tlf!("Deleted preset “{active}”", active = name)
                        }
                        Err(e) => e,
                    };
                }
                NamedPresetEvent::File(request) => self.preset_file(request, &labels),
                _ => changed = false,
            }
        }
        if self.draft.label_presets.is_none() {
            self.draft.label_presets = Some(self.app.session.label_presets().into_iter().map(|(p, _)| p).collect());
        }
        if !self.draft.message.is_empty() {
            let message = self.draft.message.clone();
            text_line(ui, &message);
        }
        changed
    }

    /// Save the dialog's labels as a new preset file in the presets folder under the name typed and select it; a name
    /// the folder can't take (`Session::save_label_preset`) is refused with why.
    fn create_preset(&mut self, name: &str, labels: &settings::LabelPrefs) {
        if self.app.session.label_presets_dir().is_none() {
            self.draft.message = tl!("the presets folder is not available in this session").to_string();
            return;
        }
        let written = self.app.session.save_label_preset(name, labels);
        self.draft.label_presets = None;
        self.draft.message = match written {
            Ok(preset) => {
                put(&mut self.draft.values, "labels.preset", json!(preset.name));
                tlf!("Saved preset “{name}”", name = preset.name)
            }
            Err(e) => e,
        };
    }

    fn preset_file(&mut self, request: PresetFileRequest, labels: &settings::LabelPrefs) {
        let name = tl!("Label Color Presets");
        match request {
            PresetFileRequest::Open { .. } => {
                self.app.pick_ui(PickRequest::open("labelPresets").title(name).filter(name, &["json"]), import_picked);
            }
            PresetFileRequest::Save { file_name, .. } => {
                let labels = labels.clone();
                self.app.pick_ui(PickRequest::save("labelPresets").title(name).filter(name, &["json"]).file_name(file_name), move |app, picked| {
                    export_picked(app, &picked, &labels);
                });
            }
            PresetFileRequest::RevealFolder { .. } => {
                let Some(dir) = self.app.session.label_presets_dir() else { return };
                match std::fs::create_dir_all(&dir) {
                    Ok(()) => request_open(&self.ctx, OpenRequest::File(dir)),
                    Err(e) => self.draft.message = e.to_string(),
                }
            }
            _ => {}
        }
    }

    /// The Appearance page over the suite's selection; the favourites are the saved `favoriteThemes`.
    fn appearance(&mut self, ui: &mut Ui) -> bool {
        let Ok(app) = AppId::parse(appearance::APP_ID) else { return false };
        // FilmCraft shows and changes the suite's choice, so the page shows that one too.
        let mut view = self.app.theme.app_view(&app);
        view.shown = view.suite.clone();
        let saved: Vec<String> = serde_json::from_value(get(&self.draft.values, "appearance.favoriteThemes").clone()).unwrap_or_default();
        let favorites: Vec<ThemeId> = saved.iter().map(|name| appearance::theme_for(name).0).collect();
        let output = AppearancePage::new(&view, Bind::bound(&mut self.draft.selection)).favorites(&favorites).size(false).text_size(false).show(ui);
        let mut changed = output.changed;
        if let Some(id) = output.favorite_toggled {
            let mut saved = saved;
            if let Some(at) = favorites.iter().position(|f| *f == id) {
                saved.remove(at);
            } else {
                let name = settings::LIGHT_THEMES
                    .iter()
                    .chain(settings::DARK_THEMES)
                    .map(|(name, _)| *name)
                    .find(|name| appearance::theme_for(name).0 == id)
                    .unwrap_or(id.as_str());
                saved.push(name.to_string());
            }
            put(&mut self.draft.values, "appearance.favoriteThemes", json!(saved));
            changed = true;
        }
        changed
    }

    fn path_row(&mut self, ui: &mut Ui, f: &Field) -> bool {
        let current = choice_text(get(&self.draft.values, f.key));
        let mut shown = current.clone();
        let key = format!("settings.{}", f.key);
        let output = PathRow::new(UiLabel::from(t(f.label).to_string()), Bind::bound(&mut shown))
            .placeholder(UiLabel::from(tl!("Default location").to_string()))
            .pick(PickRequest::folder("preferences"))
            .automation_key(key.clone())
            .browse_key(format!("{key}.browse"))
            .show(ui);
        if let Some(picked) = output.picked {
            shown = picked;
        }
        if shown == current {
            return false;
        }
        put(&mut self.draft.values, f.key, json!(shown));
        true
    }

    fn font_row(&mut self, ui: &mut Ui, f: &Field) -> bool {
        let current = choice_text(get(&self.draft.values, f.key));
        let mut shown = current.clone();
        FontPicker::new(UiLabel::from(t(f.label).to_string()), Bind::bound(&mut shown), Catalog::global()).show(ui);
        if shown == current {
            return false;
        }
        put(&mut self.draft.values, f.key, json!(shown));
        true
    }

    fn command_button(&mut self, ui: &mut Ui, id: &str, label: &str, command: &str) -> bool {
        // A labelled row of its group: its caption stands in the group's label column, the button in the value column.
        let mut clicked = false;
        craft::ui::form::Field::new(UiLabel::from(tl!("Remove Media Cache Files").to_string())).show(ui, |ui, _| {
            clicked = Button::new(UiLabel::from(t(label).to_string())).automation_key(format!("settings.{id}")).show(ui).clicked();
        });
        if clicked {
            self.draft.message = match self.app.session.execute(command, json!({})) {
                Ok(v) => tlf!("Deleted {n} file(s), {size}.", n = v["files"].as_u64().unwrap_or(0), size = mb(v["bytes"].as_u64().unwrap_or(0))),
                Err(e) => e.to_string(),
            };
            self.draft.cache_info = Value::Null;
        }
        if !self.draft.message.is_empty() {
            let message = self.draft.message.clone();
            text_line(ui, &message);
        }
        false
    }

    /// Rescan beside "Scan the plug-in folders at every startup", and what the last scan found.
    fn audio_plugin_scan(&mut self, ui: &mut Ui) -> bool {
        if !filmcraft_engine::audio_plugins::available() {
            text_line(ui, tl!("Audio plug-ins cannot be hosted in this build."));
            return false;
        }
        let mut clicked = false;
        let scanning = filmcraft_engine::audio_plugins::scanning();
        // the row's caption names the button, so it starts with the button's text (AGENTS.md rule 21); while a scan
        // runs the button is off and the line below says so
        craft::ui::form::Field::new(UiLabel::from(tl!("Rescan plug-in folders").to_string())).show(ui, |ui, _| {
            clicked = Button::new(UiLabel::from(tl!("Rescan").to_string())).enabled(!scanning).automation_key("settings.plugins.rescan").show(ui).clicked();
        });
        if clicked {
            crate::panels::effects::rescan_plugins(self.app);
        }
        if scanning {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
            text_line(ui, tl!("Scanning the audio plug-in folders…"));
            return false;
        }
        let found = filmcraft_project::plugin::scanned();
        let scan = filmcraft_engine::audio_plugins::last_scan();
        if scan.scanned_at == 0 && found.is_empty() {
            text_line(ui, tl!("The plug-in folders have not been scanned yet."));
            return false;
        }
        let count = |f: filmcraft_project::plugin::PluginFormat| found.iter().filter(|d| d.format == f).count();
        use filmcraft_project::plugin::PluginFormat as F;
        let line = if filmcraft_engine::audio_plugins::formats().contains(&F::AudioUnit) {
            tlf!(
                "Audio plug-ins found: {total} (VST3 {vst3}, CLAP {clap}, LV2 {lv2}, Audio Units {au}).",
                total = found.len(),
                vst3 = count(F::Vst3),
                clap = count(F::Clap),
                lv2 = count(F::Lv2),
                au = count(F::AudioUnit)
            )
        } else {
            tlf!(
                "Audio plug-ins found: {total} (VST3 {vst3}, CLAP {clap}, LV2 {lv2}).",
                total = found.len(),
                vst3 = count(F::Vst3),
                clap = count(F::Clap),
                lv2 = count(F::Lv2)
            )
        };
        text_line(ui, &line);
        if !scan.failures.is_empty() {
            text_line(ui, &tlf!("{n} plug-in file(s) could not be read; see the log for why.", n = scan.failures.len()));
        }
        if let Some(e) = &scan.save_error {
            text_line(ui, &tlf!("The list was not saved ({error}): the next start without a scan uses the previous one.", error = e));
        }
        false
    }

    /// The chosen speech model on this computer, with a way to remove it (G19).
    fn speech_model_info(&mut self, ui: &mut Ui) -> bool {
        let id = choice_text(get(&self.draft.values, "mediaAnalysis.whisperModel"));
        let busy = filmcraft_engine::transcript::downloading(&id);
        let generation = filmcraft_engine::transcript::models_generation();
        let info = &mut self.draft.speech_model_info;
        // look again when the choice changes, a download of it starts, or the models on disk changed (a download ended or
        // a model was removed, here or by automation)
        if info["model"].as_str() != Some(id.as_str()) || info["busy"].as_bool() != Some(busy) || info["generation"].as_u64() != Some(generation) {
            *info = match (filmcraft_engine::transcript::model_status(&id), filmcraft_engine::transcript::model_leftovers(&id)) {
                (Some((m, _, complete)), Some((bytes, any))) => {
                    json!({"model": id, "name": m.name, "bytes": bytes, "any": any, "complete": complete, "busy": busy, "generation": generation})
                }
                _ => json!({"model": id, "busy": busy, "generation": generation}),
            };
        }
        let Some(name) = info["name"].as_str().map(str::to_string) else { return false };
        // everything Remove would delete, partial downloads included
        let bytes = info["bytes"].as_u64().unwrap_or(0);
        let any = info["any"].as_bool() == Some(true);
        let text = match (any, info["complete"].as_bool() == Some(true)) {
            (false, _) => tlf!("{model} is not downloaded. Transcribe asks before downloading it.", model = name),
            (true, true) => tlf!("{model} is downloaded ({size}).", model = name, size = mb(bytes)),
            (true, false) => tlf!("Part of {model} is downloaded ({size}).", model = name, size = mb(bytes)),
        };
        text_line(ui, &text);
        if !any {
            return false;
        }
        // two steps: the files take a new download to get back
        let confirming = info["confirm"].as_bool() == Some(true);
        let (mut remove, mut keep) = (false, false);
        craft::ui::form::Field::new(UiLabel::from(tl!("Downloaded speech model").to_string())).show(ui, |ui, _| {
            craft::ui::layout_components::Row::new().show(ui, |ui, _| {
                let label = if confirming { tlf!("Remove {model}, {size}", model = name, size = mb(bytes)) } else { tl!("Remove…").to_string() };
                remove = Button::new(UiLabel::from(label)).enabled(!busy).automation_key("settings.mediaAnalysis.removeSpeechModel").show(ui).clicked();
                if confirming {
                    keep = Button::new(UiLabel::from(tl!("Keep").to_string())).automation_key("settings.mediaAnalysis.keepSpeechModel").show(ui).clicked();
                }
            });
        });
        if remove && !confirming {
            self.draft.speech_model_info["confirm"] = json!(true);
        } else if remove {
            self.draft.message = match self.app.session.execute("transcript.removeModel", json!({"model": id})) {
                Ok(v) => tlf!("Removed {model}, {size}.", model = name, size = mb(v["bytes"].as_u64().unwrap_or(0))),
                Err(e) => e.to_string(),
            };
            self.draft.speech_model_info = Value::Null;
        } else if keep {
            self.draft.speech_model_info["confirm"] = json!(false);
        }
        if !self.draft.message.is_empty() {
            let message = self.draft.message.clone();
            text_line(ui, &message);
        }
        false
    }

    fn info(&mut self, ui: &mut Ui, name: &str) {
        match name {
            "memoryInfo" => {
                let (used, budget) = self.app.frames.cache_usage();
                text_line(
                    ui,
                    &tlf!("Decoded frames held for the monitors and thumbnails: {used} of {budget}.", used = mb(used as u64), budget = mb(budget as u64)),
                );
                text_line(ui, tl!("FilmCraft keeps the rest of the RAM free for other applications."));
            }
            "mediaCacheInfo" => {
                if self.draft.cache_info.is_null() {
                    self.draft.cache_info = self.app.session.execute("mediaCache.info", json!({})).unwrap_or(json!({}));
                }
                let info = &self.draft.cache_info;
                let loc = info["location"].as_str().unwrap_or(tl!("not available in this session")).to_string();
                let size = mb(info["bytes"].as_u64().unwrap_or(0));
                let files = info["files"].as_u64().unwrap_or(0);
                text_line(ui, &tlf!("Currently: {loc} — {files} file(s), {size}", loc, files, size));
            }
            "outputMapping" => {
                let ch = self.draft.devices.as_ref().map_or(0, |x| x.output_channels);
                let l = get(&self.draft.values, "audioHardware.mapLeft").as_u64().unwrap_or(0) + 1;
                let r = get(&self.draft.values, "audioHardware.mapRight").as_u64().unwrap_or(1) + 1;
                let dev = if ch > 0 { tlf!(" ({ch} output channels)", ch) } else { String::new() };
                text_line(
                    ui,
                    &tlf!(
                        "Programme left → device output {l}, right → device output {r}{dev}. Outputs beyond the device's channels fall back to 1 and 2.",
                        l,
                        r,
                        dev
                    ),
                );
            }
            _ => {
                let status = self.app.session.execute("file.autoSaveStatus", json!({})).unwrap_or_default();
                if let Some(dir) = status["autoSaveDir"].as_str() {
                    text_line(ui, &tlf!("Auto-saves go to: {dir}", dir));
                }
                if let Some(dir) = status["sessionDir"].as_str() {
                    text_line(ui, &tlf!("Recovery copy: {dir}", dir));
                }
                let last = match (status["lastAutoSaveAt"].as_str(), status["lastJournalAt"].as_str()) {
                    (Some(a), Some(j)) => tlf!("Last auto-save {a} · last recovery copy {j}", a, j),
                    (Some(a), None) => tlf!("Last auto-save {a}", a),
                    (None, Some(j)) => tlf!("Last recovery copy {j}", j),
                    (None, None) => String::new(),
                };
                if !last.is_empty() {
                    text_line(ui, &last);
                }
            }
        }
    }
}

/// A picked preset file imported into the presets folder and chosen in the draft.
fn import_picked(app: &mut FilmcraftApp, picked: Picked) {
    let Some(path) = picked.first_path() else { return };
    let imported = app.session.import_label_preset(&path);
    let Some(d) = app.ui.settings.as_mut() else { return };
    d.label_presets = None;
    match imported {
        Ok(p) => {
            d.message = tlf!("Imported “{name}”", name = p.name.clone());
            SettingsModel::apply_preset(d, &p);
        }
        Err(e) => d.message = e,
    }
}

/// The dialog's labels written to the picked file.
fn export_picked(app: &mut FilmcraftApp, picked: &Picked, labels: &settings::LabelPrefs) {
    let Some(path) = picked.first_path() else { return };
    let message = match settings::LabelPreset::export(&path, labels) {
        Ok(_) => tlf!("Exported to {path}", path = path.to_string_lossy()),
        Err(e) => e,
    };
    if let Some(d) = app.ui.settings.as_mut() {
        d.message = message;
    }
}

impl PreferencesModel for SettingsModel<'_> {
    fn pages(&self) -> Vec<PageSpec<'_>> {
        settings::categories().iter().map(|c| self.page(c)).collect()
    }

    fn set(&mut self, key: &str, value: PrefValue) {
        self.store(key, value);
    }

    fn set_color(&mut self, key: &str, color: Srgba) {
        put(&mut self.draft.values, key, json!(color.to_hex()));
    }

    fn custom_row(&mut self, ui: &mut Ui, key: &str) -> bool {
        match key {
            "labelColors" => self.label_colors(ui),
            "labelPresets" => self.label_presets(ui),
            "appearanceModes" => self.appearance(ui),
            "agents" => self.agents_page(ui),
            "speechModelInfo" => self.speech_model_info(ui),
            "audioPluginScan" => self.audio_plugin_scan(ui),
            "memoryInfo" | "mediaCacheInfo" | "outputMapping" | "autoSaveStatus" => {
                self.info(ui, key);
                false
            }
            _ => {
                if let Some((label, command)) = button_row(key) {
                    return self.command_button(ui, key, label, command);
                }
                match settings::field(key) {
                    Some(f) if matches!(f.kind, Kind::Path) => self.path_row(ui, &f),
                    Some(f) if matches!(f.kind, Kind::Font) => self.font_row(ui, &f),
                    // A `Row::Note` is keyed by its text.
                    _ => {
                        text_line(ui, t(key));
                        false
                    }
                }
            }
        }
    }

    fn custom_page(&mut self, _ui: &mut Ui, _page: &str) -> bool {
        false
    }

    /// The page back to its defaults, keeping the recent-projects list and the saved copy of the suite's theme
    /// selection (`appearance.lastSuite`, which no edit of a page writes). Appearance also puts the pending suite
    /// selection back to the default appearance, which OK then hands to the suite.
    fn reset_page(&mut self, page: &str) {
        let defaults = filmcraft_engine::autosave::Preferences::default().to_value();
        let keep = get(&self.draft.values, "general.recentProjects").clone();
        let suite = get(&self.draft.values, "appearance.lastSuite").clone();
        self.draft.values[page] = defaults[page].clone();
        put(&mut self.draft.values, "general.recentProjects", keep);
        put(&mut self.draft.values, "appearance.lastSuite", suite);
        if page == "appearance" {
            self.draft.selection = appearance::default_selection();
        }
        if page == AGENTS && self.app.synthetic_pass {
            self.draft.agents_by_control = true;
        }
        if page == "plugins" && self.app.synthetic_pass {
            self.draft.scan_at_startup_by_control = true;
        }
    }

    fn nested(&mut self, ui: &mut Ui) {
        if let Some((key, color)) = show_color_dialog(ui, &mut self.draft.picking) {
            self.set_color(&key, color);
        }
    }

    fn nested_open(&self) -> bool {
        self.draft.picking.is_some()
    }
}

impl PreferencesDraft for SettingsModel<'_> {
    fn differs(&self) -> bool {
        let mut changes = Map::new();
        diff("", &self.app.session.prefs.to_value(), &self.draft.values, &mut changes);
        // OK never writes the hidden-card flag (see `save`), so a difference in it is not a change to save.
        changes.remove("general.hideDemoProject");
        !changes.is_empty() || !self.draft.selection.is_empty() || self.draft.save_pending
    }

    fn apply(&mut self) -> Result<(), String> {
        if let Some(error) = self.app.holds.prefs_set_error.clone() {
            return Err(error);
        }
        if let Err(error) = save(self.app, &mut self.draft) {
            self.draft.message = error.clone();
            return Err(error);
        }
        let selection = std::mem::take(&mut self.draft.selection);
        if !selection.is_empty() {
            self.app.theme.change(Scope::Suite, selection);
        }
        self.app.apply_prefs(&self.ctx);
        Ok(())
    }

    fn cancel(&mut self) {
        self.draft.selection = SelectionChange::default();
    }
}

impl SettingsModel<'_> {
    /// Settings ▸ AI Integrations: without the suite's `AI-MCP` flag FilmCraft's own consent
    /// (`integrations.connectAgents`), then the shared Agents page (`craft::automation::ui::agents`)
    /// over the `integrations` section of the draft. OK saves them with [`apply_agent_settings`]; a
    /// change control input made is marked, and OK puts it back ([`person_only_agent_settings`]).
    #[cfg(not(target_arch = "wasm32"))]
    fn agents_page(&mut self, ui: &mut Ui) -> bool {
        let mcp_flag = self.app.agents.mcp_flag();
        let status = self.app.agents.status();
        let mut changed = false;
        if !self.app.agents.can_take_agents() {
            // A Nightly launch runs no agent link: offering the switch would connect nothing.
            text_line(
                ui,
                tl!(
                    "This Nightly window can't take AI agents. Use the stable FilmCraft for them, or plain filmcraft-cli mcp --headless, which works without a window."
                ),
            );
        } else if !mcp_flag {
            // Without the flag FilmCraft's own consent lets agents in (`integrations.connectAgents`, off by
            // default, as PhotoCraft's); the shared page below then shows Allow Agent Control and Control
            // Port. This checkbox, a line on what it does and where the link stands come first.
            let key = "integrations.connectAgents";
            let on = get(&self.draft.values, key).as_bool().unwrap_or(false);
            if let Some(on) =
                Checkbox::new(Bind::given(on)).label(tl!("Let AI agents use this window")).automation_key(format!("settings.{key}")).show(ui).value().copied()
            {
                put(&mut self.draft.values, key, json!(on));
                changed = true;
            }
            text_line(
                ui,
                tl!(
                    "AI apps on this computer can then open, edit and save projects in this window through plain filmcraft-cli mcp, which finds the window by itself."
                ),
            );
            let words = craft::ui::runtime::env::Env::of(ui).words::<craft::automation::ui::agents::AgentsWords>();
            if status.launch_flags {
                text_line(ui, words.managed.as_str());
            } else if let Some(problem) = &status.problem {
                text_line(ui, &words.problem(problem, "FilmCraft"));
            } else if let Some(port) = status.port {
                text_line(ui, &words.listening.fill(&[("port", &port.to_string())]));
            }
        }
        let mut draft = craft::ui::patterns::preferences::SettingsDraft::default();
        if let Err(e) = draft.replace(&json!({ AGENTS: self.draft.values[AGENTS].clone() })) {
            text_line(ui, &e.to_string());
            return changed;
        }
        let out = craft::automation::ui::agents::AgentsPage::new(AGENTS, &mut draft, &status).mcp_flag(mcp_flag).show(ui);
        if out.changed
            && let Some(values) = draft.to::<Value>()
        {
            // The shared page knows only the framework's keys: FilmCraft's `connectAgents` stays as set.
            let connect = self.draft.values[AGENTS].get("connectAgents").cloned();
            self.draft.values[AGENTS] = values[AGENTS].clone();
            if let (Some(connect), Some(section)) = (connect, self.draft.values[AGENTS].as_object_mut()) {
                section.insert("connectAgents".into(), connect);
            }
            changed = true;
        }
        // Typed, picked or reset by control input (`ui.click`, `ui.type`, `ui.key`): an agent's change.
        if changed && self.app.synthetic_pass {
            self.draft.agents_by_control = true;
        }
        changed
    }

    #[cfg(target_arch = "wasm32")]
    fn agents_page(&mut self, ui: &mut Ui) -> bool {
        text_line(ui, tl!("AI apps work with the desktop app; the web version has no connection for them."));
        false
    }
}

/// The settings section of the agent settings (Settings ▸ AI Integrations).
const AGENTS: &str = "integrations";

/// OK: the draft's changes saved, the agent settings first ([`apply_agent_settings`]). A save that
/// fails after the session took the values (`Session::set_prefs` sets them, then writes the file) is
/// tried again by the next OK, which would otherwise find no difference and close.
fn save(app: &mut FilmcraftApp, d: &mut SettingsDraft) -> Result<(), String> {
    let mut changes = Map::new();
    diff("", &app.session.prefs.to_value(), &d.values, &mut changes);
    // The saved theme selection is the theme store's, kept current while the dialog is open: the
    // draft's copy is the one from when it opened. So is its copy of Home's hidden Demo project card, which no page
    // shows: the trash can on the card (`home.hideDemoProject`), `prefs.set` and a reset of all settings change it.
    changes.retain(|key, _| !settings::is_last_suite_key(key) && key != "general.hideDemoProject");
    person_only_agent_settings(app, d, &mut changes)?;
    person_only_scan_at_startup(app, d, &mut changes)?;
    let saved = apply_agent_settings(app, &d.values, &mut changes).and_then(|()| apply_scan_at_startup(app, &mut changes)).and_then(|()| {
        if !changes.is_empty() {
            app.session.execute("prefs.set", json!({ "values": changes })).map(drop).map_err(|e| e.to_string())
        } else if d.save_pending {
            app.session.set_prefs(app.session.prefs.clone()).map_err(|e| format!("saving preferences: {e}"))
        } else {
            Ok(())
        }
    });
    d.save_pending = saved.is_err();
    saved
}

/// OK, before the agent settings are saved: Settings › AI Integrations names the folders agents may
/// use, so only the person changes it. Values control input changed, or an OK control input clicked,
/// are not saved: they go back to the saved ones, and the window stays open and says why.
fn person_only_agent_settings(app: &FilmcraftApp, d: &mut SettingsDraft, changes: &mut Map<String, Value>) -> Result<(), String> {
    let touched = changes.keys().any(|key| key == AGENTS || key.starts_with("integrations."));
    if !touched || !(d.agents_by_control || app.synthetic_pass) {
        return Ok(());
    }
    d.values[AGENTS] = app.session.prefs.to_value()[AGENTS].clone();
    d.agents_by_control = false;
    changes.retain(|key, _| key != AGENTS && !key.starts_with("integrations."));
    Err(tl!("Only you can change AI Integrations: these values were changed by an agent or a script, so they were put back. Set them yourself and click OK.")
        .to_string())
}

/// Settings › Audio Plug-ins' startup scan (a scan at every start loads whatever plug-ins the
/// folders then hold).
const SCAN_AT_STARTUP: &str = "plugins.scanAtStartup";

/// OK, before the startup scan setting is saved: only the person turns it on. Turned on by control
/// input, or with OK clicked by control input, it goes back to the saved value, and the window
/// stays open and says why. Turning it off is anyone's.
fn person_only_scan_at_startup(app: &FilmcraftApp, d: &mut SettingsDraft, changes: &mut Map<String, Value>) -> Result<(), String> {
    let on = changes.get(SCAN_AT_STARTUP).is_some_and(|v| v == &json!(true));
    if !on || !(d.scan_at_startup_by_control || app.synthetic_pass) {
        return Ok(());
    }
    put(&mut d.values, SCAN_AT_STARTUP, json!(app.session.prefs.plugins.scan_at_startup));
    d.scan_at_startup_by_control = false;
    changes.remove(SCAN_AT_STARTUP);
    Err(tl!("Only you can turn on the startup plug-in scan: it was turned on by an agent or a script, so it was put back. Turn it on yourself and click OK.")
        .to_string())
}

/// OK: the startup scan setting goes through
/// [`filmcraft_engine::Session::set_plugin_scan_at_startup`], since `prefs.set` refuses to turn it
/// on; the rest of `changes` stays for `prefs.set`.
fn apply_scan_at_startup(app: &mut FilmcraftApp, changes: &mut Map<String, Value>) -> Result<(), String> {
    let Some(v) = changes.remove(SCAN_AT_STARTUP) else { return Ok(()) };
    app.session.set_plugin_scan_at_startup(v.as_bool().unwrap_or(false)).map_err(|e| format!("saving preferences: {e}"))
}

/// OK: the agent settings go through [`filmcraft_engine::Session::set_agent_settings`], since no
/// command may change them (an agent could widen its own folders); the rest of `changes` stays for
/// `prefs.set`.
fn apply_agent_settings(app: &mut FilmcraftApp, values: &Value, changes: &mut Map<String, Value>) -> Result<(), String> {
    let before = changes.len();
    changes.retain(|key, _| key != AGENTS && !key.starts_with("integrations."));
    if changes.len() == before {
        return Ok(());
    }
    let agents = serde_json::from_value(values[AGENTS].clone()).map_err(|e| e.to_string())?;
    app.session.set_agent_settings(agents).map_err(|e| format!("saving preferences: {e}"))
}

/// The colour dialog a swatch opened, drawn in the window's viewport over its page: the app's colour editor inline,
/// as production's swatch opened its editor in place. OK answers the request's row with the colour and ends the
/// dialog; Cancel, Escape or its close box end it with the row unchanged.
fn show_color_dialog(ui: &mut Ui, picking: &mut Option<ColorPick>) -> Option<(String, Srgba)> {
    use craft::ui::dialog::{Dialog, DialogResult};
    use craft::ui::sections::{DialogRole, FooterButton};
    let pick = picking.as_mut()?;
    let title = pick.request.title.clone().unwrap_or_else(|| tl!("Color Picker").into());
    // Open for as long as a request waits: each request opens it afresh.
    let mut open = true;
    let shown = Dialog::new(title)
        .automation_key("settings.color")
        .opened(craft::ui::contract::Bind::bound(&mut open))
        .buttons([FooterButton::new(tl!("Cancel"), DialogRole::Cancel).key("cancel"), FooterButton::new(tl!("OK"), DialogRole::Accept).key("ok")])
        .show(ui, |ui, _| {
            let _ = crate::widgets::color_picker::show(ui, "settings.color.picker", &mut pick.value, None, craft::color_ui::ui::ColorPickerLayout::Compact);
        });
    let answer = shown.output.result(|| (pick.request.key.clone(), pick.value.color))?;
    picking.take();
    match answer {
        DialogResult::Ok(answer) => Some(answer),
        _ => None,
    }
}

/// The alpha of the black Preferences lays over the window: egui's modal backdrop, which production's Preferences had.
const PREFERENCES_SHADE: u8 = 100;

/// Draw the window; returns whether it stays open.
pub fn show(app: &mut FilmcraftApp, ui: &mut Ui) -> bool {
    let Some(mut draft) = app.ui.settings.take() else { return false };
    let mut state = std::mem::take(&mut draft.window);
    state.selected = draft.page.clone();
    let mut model = SettingsModel::new(app, ui.ctx().clone(), draft);
    // Production's Preferences stood Cancel and the accented OK at the end edge, round-ended 82 by 30 buttons, and
    // dimmed the window behind it (black at 100), where FilmCraft's other dialogs leave it clear.
    let output = craft::ui::runtime::env::with_env(
        ui,
        |overrides| {
            overrides.values.set(craft::ui::sections::DialogFooterLook::End);
            overrides.values.set(craft::ui::sections::DialogButtonLook::Pill);
            overrides.values.set(craft::ui::buttons::DialogButtonSize::new(82.0, 30.0));
            overrides.values.set(craft::ui::style::ModalBackdrop::Shade(PREFERENCES_SHADE));
        },
        |ui| {
            PreferencesWindow::new(Bind::bound(&mut state))
                .layout(PreferencesLayout::ClassicFooter)
                .embedded()
                .help(help_url())
                .automation_key("settings")
                .show(ui, &mut model)
        },
    );
    let mut draft = model.draft;
    // A sidebar click changes the selection for the next pass. output.page still names the page drawn this pass.
    draft.page.clone_from(&state.selected);
    draft.window = state;
    if let Some(request) = output.pick_color {
        draft.picking = Some(ColorPick::new(request));
    }
    if output.closed.is_some() {
        return false;
    }
    app.ui.settings = Some(draft);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> FilmcraftApp {
        FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default())
    }

    /// An agent can't let itself in: a request over the agent link or `--control` (both run through
    /// `control::handle`) that sets Let AI agents use this window or the Control Port, by command or in
    /// the open dialog, is refused, and nothing changes.
    #[test]
    fn an_agent_request_cannot_turn_its_own_consent_on() {
        let mut app = app();
        let ctx = egui::Context::default();
        let before = app.session.prefs.integrations.clone();
        for params in [
            json!({"command": "prefs.set", "params": {"values": {"integrations.connectAgents": true}}}),
            json!({"command": "prefs.set", "params": {"key": "integrations.connectAgents", "value": true}}),
            json!({"command": "prefs.set", "params": {"values": {"integrations": {"connectAgents": true, "controlPort": 9886}}}}),
            json!({"command": "prefs.reset", "params": {"category": "integrations"}}),
        ] {
            let (req, _reply) = crate::control::ControlRequest::new("engine.execute", params.clone());
            let craft::automation::Reply::Done(reply) = crate::control::handle(&mut app, &ctx, &req) else { panic!("{params}: no reply") };
            assert_eq!(reply["ok"], json!(false), "{params}: {reply}");
        }
        open(&mut app, "integrations").unwrap();
        assert!(patch(&mut app, &json!({"values": {"integrations.connectAgents": true}})).is_err());
        assert!(patch(&mut app, &json!({"values": {"integrations.controlPort": 9886}})).is_err());
        assert_eq!(get(&app.ui.settings.as_ref().unwrap().values, "integrations.connectAgents"), &json!(false));
        assert_eq!(app.session.prefs.integrations, before, "consent and port unchanged");
        assert!(!app.agents.allowed(&app.session.prefs.integrations));
    }

    /// Control input (an agent's `ui.click` / `ui.type`) can't change Settings › AI Integrations: the
    /// window puts the values back and says so; the person's own change saves.
    #[test]
    fn control_input_does_not_save_the_agent_settings() {
        let mut app = app();
        open(&mut app, "integrations").unwrap();
        let mut d = app.ui.settings.take().unwrap();
        put(&mut d.values, "integrations.readRoot", json!("/wider"));
        let mut changes = Map::new();
        diff("", &app.session.prefs.to_value(), &d.values, &mut changes);
        app.synthetic_pass = true;
        assert!(person_only_agent_settings(&app, &mut d, &mut changes).is_err());
        assert!(changes.is_empty());
        assert_eq!(get(&d.values, "integrations.readRoot"), &json!(""), "put back");
        assert_eq!(app.session.prefs.integrations.read_root, "");

        // `ui.set` doesn't fill the values in for the person's next OK either.
        app.ui.settings = Some(d);
        assert!(patch(&mut app, &json!({"values": {"integrations.readRoot": "/wider"}})).is_err());
        assert!(patch(&mut app, &json!({"values": {"integrations": {"readRoot": "/wider"}}})).is_err());
        assert!(patch(&mut app, &json!({"values": {"integrations/readRoot": "/wider"}})).is_err());
        let mut d = app.ui.settings.take().unwrap();
        assert_eq!(get(&d.values, "integrations.readRoot"), &json!(""));

        // Typed by control input earlier, OK clicked by the person: still not saved.
        put(&mut d.values, "integrations.readRoot", json!("/wider"));
        d.agents_by_control = true;
        app.synthetic_pass = false;
        let mut changes = Map::new();
        diff("", &app.session.prefs.to_value(), &d.values, &mut changes);
        assert!(person_only_agent_settings(&app, &mut d, &mut changes).is_err());

        // The person's own change goes through.
        put(&mut d.values, "integrations.readRoot", json!("/mine"));
        let mut changes = Map::new();
        diff("", &app.session.prefs.to_value(), &d.values, &mut changes);
        person_only_agent_settings(&app, &mut d, &mut changes).unwrap();
        apply_agent_settings(&mut app, &d.values, &mut changes).unwrap();
        assert_eq!(app.session.prefs.integrations.read_root, "/mine");
    }

    /// Settings › Audio Plug-ins' startup scan: the person's OK turns it on (though `prefs.set`
    /// refuses to); control input can't, by patching the draft, clicking it, or clicking OK.
    #[test]
    fn only_the_person_turns_the_startup_scan_on() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        open(&mut app, "plugins").unwrap();
        assert!(patch(&mut app, &json!({"values": {"plugins.scanAtStartup": true}})).is_err());
        assert!(patch(&mut app, &json!({"values": {"plugins": {"scanAtStartup": true}}})).is_err());
        assert!(patch(&mut app, &json!({"values": {"plugins/scanAtStartup": true}})).is_err());
        let mut d = app.ui.settings.take().unwrap();
        assert_eq!(get(&d.values, SCAN_AT_STARTUP), &json!(false));
        // turned on by the person, OK clicked by control input: put back
        put(&mut d.values, SCAN_AT_STARTUP, json!(true));
        app.synthetic_pass = true;
        assert!(save(&mut app, &mut d).is_err());
        assert!(!app.session.prefs.plugins.scan_at_startup);
        assert_eq!(get(&d.values, SCAN_AT_STARTUP), &json!(false), "put back");
        // turned on by control input earlier, OK clicked by the person: still not saved
        put(&mut d.values, SCAN_AT_STARTUP, json!(true));
        d.scan_at_startup_by_control = true;
        app.synthetic_pass = false;
        assert!(save(&mut app, &mut d).is_err());
        assert!(!app.session.prefs.plugins.scan_at_startup);
        // the person's own change and OK: saved, with the other changes
        put(&mut d.values, SCAN_AT_STARTUP, json!(true));
        put(&mut d.values, "autoSave.maxVersions", json!(9));
        save(&mut app, &mut d).unwrap();
        assert!(app.session.prefs.plugins.scan_at_startup);
        assert_eq!(app.session.prefs.to_value()["autoSave"]["maxVersions"], json!(9));
        // automation still can't turn it on; anyone may turn it off
        assert!(app.session.execute("prefs.set", json!({"key": "plugins.scanAtStartup", "value": false})).is_ok());
        assert!(app.session.execute("prefs.set", json!({"key": "plugins.scanAtStartup", "value": true})).is_err());
        assert!(!app.session.prefs.plugins.scan_at_startup);
    }

    /// Control input that reset the page earlier does not keep the person's own tick from saving.
    #[test]
    fn the_persons_tick_after_a_control_input_reset_saves() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        open(&mut app, "plugins").unwrap();
        let d = app.ui.settings.take().unwrap();
        let mut model = SettingsModel::new(&mut app, egui::Context::default(), d);
        model.app.synthetic_pass = true;
        model.reset_page("plugins");
        model.app.synthetic_pass = false;
        model.set(SCAN_AT_STARTUP, PrefValue::Bool(true));
        let mut d = model.draft;
        assert!(!d.scan_at_startup_by_control, "the value is the person's");
        save(&mut app, &mut d).unwrap();
        assert!(app.session.prefs.plugins.scan_at_startup);
    }

    /// A save that failed after the session took the values is tried again by the next OK, instead
    /// of the window closing with the change missing from the preferences file.
    #[test]
    fn ok_after_a_failed_save_writes_the_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        // The file's place is taken by a folder: the first save fails.
        std::fs::create_dir(&file).unwrap();
        let mut session = filmcraft_engine::Session::default();
        session.prefs_path = Some(file.clone());
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        open(&mut app, "autoSave").unwrap();
        let mut d = app.ui.settings.take().unwrap();
        put(&mut d.values, "autoSave.maxVersions", json!(7));
        assert!(save(&mut app, &mut d).is_err());
        std::fs::remove_dir(&file).unwrap();
        save(&mut app, &mut d).unwrap();
        assert_eq!(filmcraft_engine::autosave::Preferences::load(&file).auto_save.max_versions, 7);
    }

    /// OK saves Settings ▸ AI Integrations although `prefs.set` refuses the agent settings (an agent
    /// must not change its own folders); the other changes are left for `prefs.set`.
    #[test]
    fn ok_saves_the_agent_settings_past_prefs_set() {
        let mut app = app();
        open(&mut app, "integrations").unwrap();
        let mut d = app.ui.settings.take().unwrap();
        put(&mut d.values, "integrations.readRoot", json!("/agents/in"));
        put(&mut d.values, "integrations.whenAppClosed", json!("headless"));
        put(&mut d.values, "autoSave.maxVersions", json!(7));
        let mut changes = Map::new();
        diff("", &app.session.prefs.to_value(), &d.values, &mut changes);
        assert!(app.session.execute("prefs.set", json!({ "values": changes.clone() })).is_err(), "the command refuses them");
        apply_agent_settings(&mut app, &d.values, &mut changes).unwrap();
        assert_eq!(app.session.prefs.integrations.read_root, "/agents/in");
        assert_eq!(app.session.prefs.integrations.when_app_closed.name(), "headless");
        assert_eq!(changes.keys().collect::<Vec<_>>(), ["autoSave.maxVersions"]);
    }

    /// OK keeps the theme selection the store accepted while the dialog was open: the draft's older
    /// copy of `appearance.lastSuite` is neither written back nor a reason for the save to fail.
    #[test]
    fn ok_keeps_a_theme_selection_accepted_while_the_dialog_was_open() {
        let mut app = app();
        open(&mut app, "autoSave").unwrap();
        let mut d = app.ui.settings.take().unwrap();
        let accepted = json!({"suite": {"mode": "light"}});
        app.session.prefs.appearance.last_suite = accepted.clone();
        put(&mut d.values, "autoSave.maxVersions", json!(7));
        save(&mut app, &mut d).unwrap();
        assert_eq!(app.session.prefs.auto_save.max_versions, 7);
        assert_eq!(app.session.prefs.appearance.last_suite, accepted);
    }

    /// #457: on a desktop that reports 150%, UI Scale 100% makes a point one physical pixel. It is
    /// applied once, so Ctrl+- still zooms for the session, and Auto gives the system's scale back.
    #[test]
    fn ui_scale_overrides_the_system_scale_and_auto_restores_it() {
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        // a frame applying the settings, then the next one, where a new zoom takes effect
        let pass = |app: &mut FilmcraftApp| {
            let mut input = egui::RawInput::default();
            input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.5);
            ctx.run_ui(input.clone(), |ui| app.apply_prefs(ui.ctx())).textures_delta.clear();
            ctx.run_ui(input, |_| {}).textures_delta.clear();
            ctx.zoom_factor()
        };
        assert_eq!(pass(&mut app), 1.0, "Auto keeps the system's scale");
        app.session.execute("prefs.set", json!({"key": "appearance.uiScale", "value": "100"})).unwrap();
        assert_eq!(pass(&mut app), 1.0 / 1.5, "100% is one physical pixel per point");
        ctx.set_zoom_factor(0.9 / 1.5); // Ctrl+-
        assert_eq!(pass(&mut app), 0.9 / 1.5, "a session zoom isn't undone every frame");
        assert!(app.session.execute("prefs.set", json!({"key": "appearance.uiScale", "value": "130"})).is_err());
        app.session.execute("prefs.set", json!({"key": "appearance.uiScale", "value": "auto"})).unwrap();
        assert_eq!(pass(&mut app), 1.0);
    }

    /// The cycle moves the suite's mode System, Light, Dark, System and leaves the dark and light theme choices alone.
    #[test]
    fn appearance_button_cycles_modes_without_losing_theme_choices() {
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        set_theme(&mut app, &ctx, "dark");
        let (dark, _) = appearance::theme_for("dark");
        assert_eq!(app.theme.shown(&Scope::Suite).mode, Some(ModeChoice::Dark));
        for mode in [ModeChoice::System, ModeChoice::Light, ModeChoice::Dark, ModeChoice::System] {
            cycle_appearance(&mut app, &ctx);
            assert_eq!(app.theme.shown(&Scope::Suite).mode, Some(mode));
            assert_eq!(app.theme.shown(&Scope::Suite).theme_dark, Some(dark.clone()), "the dark theme choice survives the cycle");
        }
        // View ▸ Appearance picks a theme and fixes the mode to its family
        set_theme(&mut app, &ctx, "light");
        assert_eq!(app.theme.shown(&Scope::Suite).mode, Some(ModeChoice::Light));
        assert_eq!(app.theme.shown(&Scope::Suite).theme_dark, Some(dark));
    }

    /// Settings ▸ Appearance shows the suite's mode, which FilmCraft shows, where the suite also holds a different mode
    /// for FilmCraft alone.
    #[test]
    fn the_appearance_page_shows_the_suites_choice_over_filmcrafts_own() {
        use egui_kittest::kittest::Queryable as _;
        let _english = crate::i18n::English::hold();
        let mut app = app();
        let own = Scope::App(AppId::parse(appearance::APP_ID).unwrap());
        // in this order: a change of the suite's mode clears the mode each app has of its own
        app.theme.change(Scope::Suite, SelectionChange::mode(ModeChoice::Light));
        app.theme.change(own.clone(), SelectionChange::mode(ModeChoice::Dark));
        assert_eq!(app.theme.shown(&Scope::Suite).mode, Some(ModeChoice::Light));
        assert_eq!(app.theme.shown(&own).mode, Some(ModeChoice::Dark));
        open(&mut app, "appearance").unwrap();
        let draft = app.ui.settings.take().unwrap();
        let mut harness = crate::panels::effect_controls::ui_harness(egui::vec2(900.0, 900.0), app, move |ui, app| {
            let ctx = ui.ctx().clone();
            SettingsModel::new(app, ctx, draft.clone()).appearance(ui);
        });
        for _ in 0..3 {
            let ctx = harness.ctx.clone();
            crate::framework::before_input(&ctx, harness.state_mut());
            ctx.request_repaint();
            harness.step();
        }
        assert_eq!(harness.get_by_label("Appearance Mode").value().as_deref(), Some("Light"));
    }

    /// An app whose preferences are not persisted keeps its theme pick to itself: another such app opened
    /// after it still shows its own selection, so parallel tests (and the user's suite apps) never see it.
    #[test]
    fn an_unpersisted_app_keeps_its_theme_pick_to_itself() {
        let ctx = egui::Context::default();
        let mut picker = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        set_theme(&mut picker, &ctx, "light");
        let settle = |app: &mut FilmcraftApp, done: fn(&FilmcraftApp) -> bool| {
            for _ in 0..200 {
                app.theme.sync();
                if done(app) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        settle(&mut picker, |app| !app.theme.is_pending());
        assert_eq!(picker.theme.shown(&Scope::Suite).mode, Some(ModeChoice::Light));
        let mut other = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        settle(&mut other, |app| app.theme.selection_read());
        assert_ne!(other.theme.shown(&Scope::Suite).mode, Some(ModeChoice::Light), "the other app took up the first one's pick");
    }

    #[test]
    fn diff_lists_changed_leaves() {
        let a = json!({"timeline": {"x": 1, "y": "a"}, "labels": {"colors": {"rose": {"name": "Rose"}}}});
        let b = json!({"timeline": {"x": 2, "y": "a"}, "labels": {"colors": {"rose": {"name": "Hero"}}}});
        let mut out = Map::new();
        diff("", &a, &b, &mut out);
        assert_eq!(Value::Object(out), json!({"timeline.x": 2, "labels.colors.rose.name": "Hero"}));
    }
}
