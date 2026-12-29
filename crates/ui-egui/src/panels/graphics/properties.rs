use super::{
    ClipId, EffectInstance, FilmcraftApp, ParamValue, Rect, Tick, TrackItem, Value, graphic, is_graphic_clip, json, layer_display_name, layer_indices,
    selected_graphic, session,
};
use craft::behavior::{ColumnKey, ColumnWidth, DisplayOrder, EditEvent, IconId, ItemSource, Selection};
use craft::color_ui::ui::{ColorPopover, PickedColor};
use craft::font_catalog::Catalog;
use craft::font_manager::picker::FontPicker;
use craft::theme::{ControlSize, Srgba};
use craft::timeline::ui::keyframes::AnimationToggle;
use craft::ui::buttons::{IconButton, ToggleButton};
use craft::ui::choice::{Checkbox, Segmented};
use craft::ui::contract::{
    Bind, CollectionEvent, ColumnSpec, Entry, LabelKind, LabelScheme, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _, SideLabel,
    Sizing, ToggleColumn,
};
use craft::ui::form::{Field, FieldGroup};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::{List, ListRow, ToggleCell};
use craft::ui::notices::NoticeAction;
use craft::ui::patterns::panels::Inspector;
use craft::ui::pickers::Select;
use craft::ui::primitives::IconSpec;
use craft::ui::sections::Section;
use craft::ui::style::GlyphRole;
use craft::ui::text::{FieldLook, NumberField as CraftNumberField, TextField};
use filmcraft_project::graphic_design::{CharStyle, char_style_at, range_styles};

// ---------------------------------------------------------------------------------------------
// Properties / Essential Graphics
// ---------------------------------------------------------------------------------------------

fn pv(e: &EffectInstance, id: &str, mt: Tick) -> ParamValue {
    e.params.get(id).map(|p| p.value_at(mt)).or_else(|| e.def().and_then(|d| d.param(id)).map(|d| d.default.clone())).unwrap_or(ParamValue::Float(0.0))
}

/// `#rrggbb`, or `#rrggbbaa` when `with_alpha` and the colour is not fully opaque.
pub(crate) fn color_hex([r, g, b, a]: [u8; 4], with_alpha: bool) -> String {
    if with_alpha && a != 255 { format!("#{r:02x}{g:02x}{b:02x}{a:02x}") } else { format!("#{r:02x}{g:02x}{b:02x}") }
}

/// The formatting knobs of an inline graphics number field.
#[derive(Clone, Copy)]
struct NumericSpec<'a> {
    id: &'a str,
    speed: f64,
    range: (f64, f64),
    decimals: usize,
    unit: &'a str,
}

struct Ctx<'a> {
    clip: ClipId,
    layer: usize,
    /// The layer's index in the clip's effect list (what `effects.toggleAnimation` addresses).
    eidx: usize,
    e: &'a EffectInstance,
    mt: Tick,
    actions: Vec<(String, Value)>,
    edits: Vec<(EditEvent<Value>, String, Value)>,
    /// Characters selected with the Type tool in this layer: character properties apply to them.
    range: Option<(usize, usize)>,
    /// A colour well's picker stays open after this pass: the user edits in it, and it keeps the keyboard.
    picker_open: bool,
}

/// Character properties a Type-tool selection can carry, with their `graphics.setCharStyle` names.
fn char_style_key(id: &str) -> Option<&'static str> {
    Some(match id {
        "font" => "font",
        "font_style" => "fontStyle",
        "size" => "size",
        "fill_color" => "color",
        "stroke_color" => "strokeColor",
        "stroke2_color" => "stroke2Color",
        "stroke" => "stroke",
        "stroke_width" => "strokeWidth",
        "stroke_type" => "strokeType",
        "stroke2" => "stroke2",
        "stroke2_width" => "stroke2Width",
        "stroke2_type" => "stroke2Type",
        "faux_bold" => "bold",
        "faux_italic" => "italic",
        "underline" => "underline",
        "strikethrough" => "strikethrough",
        "tracking" => "tracking",
        "baseline_shift" => "baselineShift",
        "caps" => "caps",
        _ => return None,
    })
}

impl Ctx<'_> {
    /// What a control shows for `id`: with a Type-tool selection, a character property reads the
    /// selected characters' own style (what [`Ctx::set`] writes there), so the Fill colour and the
    /// other character controls follow an edit made with text selected (#1996); otherwise, and for
    /// characters without an override, the layer's value. The style is read at the start of the
    /// selection, so a selection with mixed styles shows its first character's.
    fn value(&self, id: &str) -> ParamValue {
        let layer = pv(self.e, id, self.mt);
        let Some((a, _)) = self.range else { return layer };
        let Some(runs) = self.e.layer.as_ref().map(|x| x.runs.as_slice()) else { return layer };
        let s = char_style_at(runs, a);
        let own = match id {
            "font" => s.font.map(ParamValue::Text),
            "font_style" => s.font_style.map(ParamValue::Text),
            "size" => s.size.map(|v| ParamValue::Float(v as f64)),
            "fill_color" => s.fill.map(ParamValue::Color),
            "stroke_color" => s.stroke_color.map(ParamValue::Color),
            "stroke2_color" => s.stroke2_color.map(ParamValue::Color),
            "stroke" => s.stroke.map(ParamValue::Bool),
            "stroke_width" => s.stroke_width.map(|v| ParamValue::Float(v as f64)),
            "stroke_type" => s.stroke_type.map(ParamValue::Choice),
            "stroke2" => s.stroke2.map(ParamValue::Bool),
            "stroke2_width" => s.stroke2_width.map(|v| ParamValue::Float(v as f64)),
            "stroke2_type" => s.stroke2_type.map(ParamValue::Choice),
            "faux_bold" => s.faux_bold.map(ParamValue::Bool),
            "faux_italic" => s.faux_italic.map(ParamValue::Bool),
            "underline" => s.underline.map(ParamValue::Bool),
            "strikethrough" => s.strikethrough.map(ParamValue::Bool),
            "tracking" => s.tracking.map(|v| ParamValue::Float(v as f64)),
            "baseline_shift" => s.baseline_shift.map(|v| ParamValue::Float(v as f64)),
            "caps" => s.caps.map(ParamValue::Choice),
            _ => None,
        };
        own.unwrap_or(layer)
    }
    /// The character overrides of each character of the Type-tool selection (empty without one).
    fn selected(&self) -> Vec<CharStyle> {
        let (Some((a, b)), Some(x)) = (self.range, self.e.layer.as_ref()) else { return Vec::new() };
        range_styles(&x.runs, graphic::text_chars(self.e, self.mt), a, b)
    }
    /// Whether the Style row's button for the boolean property `id` (bold, italic, underline,
    /// strikethrough) is on. With a Type-tool selection it is on only when every selected
    /// character has the style (its own override, else the layer's value), so a click on a mixed
    /// selection styles all of it instead of unstyling the characters that had it.
    fn flag(&self, id: &str) -> bool {
        let chars = self.selected();
        if chars.is_empty() {
            return self.value(id).as_bool().unwrap_or(false);
        }
        let layer = pv(self.e, id, self.mt).as_bool().unwrap_or(false);
        chars.iter().all(|c| {
            match id {
                "faux_bold" => c.faux_bold,
                "faux_italic" => c.faux_italic,
                "underline" => c.underline,
                "strikethrough" => c.strikethrough,
                _ => None,
            }
            .unwrap_or(layer)
        })
    }
    /// The caps the All Caps / Small Caps buttons show: 0 none, 1 all caps, 2 small caps. With a
    /// Type-tool selection the mode all selected characters share, 0 when they mix modes.
    fn caps(&self) -> u32 {
        let choice = |v: ParamValue| match v {
            ParamValue::Choice(c) => c,
            _ => 0,
        };
        let chars = self.selected();
        if chars.is_empty() {
            return choice(self.value("caps"));
        }
        let layer = choice(pv(self.e, "caps", self.mt));
        let mut caps = chars.iter().map(|c| c.caps.unwrap_or(layer));
        let first = caps.next().unwrap_or(layer);
        if caps.all(|c| c == first) { first } else { 0 }
    }
    fn set(&self, id: &str, value: Value) -> (String, Value) {
        if let (Some((a, b)), Some(key)) = (self.range, char_style_key(id)) {
            ("graphics.setCharStyle".into(), json!({"clip": self.clip.0, "layer": self.layer, "start": a, "end": b, "style": {key: value}}))
        } else {
            ("graphics.set".into(), json!({"clip": self.clip.0, "layer": self.layer, "props": {id: value}}))
        }
    }
    fn edit(&mut self, id: &str, event: EditEvent<Value>, current: Value) {
        let value = event.value().cloned().unwrap_or(current);
        let (command, params) = self.set(id, value);
        self.edits.push((event, command, params));
    }
    /// Whether `id` animates now, for the stopwatch before its label; `None` for a parameter that shows no stopwatch.
    fn animation(&self, id: &str) -> Option<bool> {
        let animatable = self.e.def().and_then(|d| d.param(id)).is_some_and(|d| d.animatable);
        if !animatable || (self.range.is_some() && char_style_key(id).is_some()) {
            return None;
        }
        Some(self.e.params.get(id).is_some_and(|p| p.is_animated()))
    }
    /// The row of `id` labelled `label`, with the parameter's stopwatch in the lead slot before the label, where the
    /// group's labels start past it; a press on the stopwatch sets `toggled`.
    fn animated_field<'f>(&self, label: &str, id: &str, toggled: &'f mut bool) -> Field<'f> {
        let field = Field::new(label.to_owned());
        let Some(animated) = self.animation(id) else { return field };
        let key = format!("graphics.prop.{id}.stopwatch");
        field.leading(move |ui, _| {
            let out = AnimationToggle::new(Bind::given(animated)).automation_key(key.clone()).show(ui);
            if out.value().is_some_and(|value| *value != animated) {
                *toggled = true;
            }
        })
    }
    fn toggle_animation(&mut self, id: &str) {
        self.actions.push(("effects.toggleAnimation".into(), json!({"clip": self.clip.0, "effect": self.eidx, "param": id})));
    }
    fn number(&mut self, ui: &mut egui::Ui, label: &str, field: NumericSpec<'_>) {
        let (id, mut toggled) = (field.id, false);
        self.animated_field(label, id, &mut toggled).show(ui, |ui, _| self.number_in(ui, label, field));
        if toggled {
            self.toggle_animation(id);
        }
    }
    fn number_in(&mut self, ui: &mut egui::Ui, label: &str, field: NumericSpec<'_>) {
        let NumericSpec { id, speed, range, decimals, unit } = field;
        let current = self.value(id).as_f64().unwrap_or(0.0);
        let out = CraftNumberField::new(label.to_owned(), Bind::given(Some(current)))
            .look(FieldLook::Inline)
            .fit(craft::ui::text::NumberFit::Value)
            .range(range.0..=range.1)
            .step(speed)
            .fixed_decimals(decimals)
            .unit(unit.to_owned())
            .automation_key(format!("graphics.prop.{id}"))
            .show(ui);
        for event in out.edit.events {
            self.edit(id, event.map(|value| json!(value.unwrap_or(current))), json!(current));
        }
    }
    fn point(&mut self, ui: &mut egui::Ui, label: &str, id: &str) {
        let point = pv(self.e, id, self.mt).as_vec2().unwrap_or_default();
        let mut toggled = false;
        self.animated_field(label, id, &mut toggled).show(ui, |ui, _| {
            Row::new().show(ui, |ui, _| {
                for (axis, current, other) in [("x", point.x, point.y), ("y", point.y, point.x)] {
                    let out = CraftNumberField::new(format!("{label} {axis}"), Bind::given(Some(current)))
                        .look(FieldLook::Inline)
                        .fit(craft::ui::text::NumberFit::Value)
                        .range(-100_000.0..=100_000.0)
                        .fixed_decimals(1)
                        .unit(axis.to_uppercase())
                        .automation_key(format!("graphics.prop.{id}.{axis}"))
                        .show(ui);
                    for event in out.edit.events {
                        let as_point = |value: Option<f64>| {
                            let value = value.unwrap_or(current);
                            if axis == "x" { json!([value, other]) } else { json!([other, value]) }
                        };
                        self.edit(id, event.map(as_point), json!([point.x, point.y]));
                    }
                }
            });
        });
        if toggled {
            self.toggle_animation(id);
        }
    }

    fn check(&mut self, ui: &mut egui::Ui, id: &str, label: &str) -> bool {
        let before = self.value(id).as_bool().unwrap_or(false);
        let key = format!("graphics.prop.{id}");
        let mut after = before;
        if label.is_empty() {
            // A check in a labelled row (Fill, Stroke): the row's name is its visible label, so the box names itself
            // by its parameter without showing it again, as production's bare check in the value column.
            let name = self.e.def().and_then(|d| d.param(id)).map_or(id, |d| crate::i18n::I18N.t(crate::i18n::lang(), d.label)).to_owned();
            Field::new(name).side(SideLabel::new().kind(LabelKind::Hidden)).sizing(Sizing::Content).show(ui, |ui, _| {
                let out = Checkbox::new(Bind::given(before)).automation_key(key.clone()).show(ui);
                after = out.value().copied().unwrap_or(before);
                for event in out.events {
                    self.edit(id, event.map(Value::from), json!(before));
                }
            });
        } else {
            let out = Checkbox::new(Bind::given(before)).label(label.to_owned()).automation_key(key).show(ui);
            after = out.value().copied().unwrap_or(before);
            for event in out.events {
                self.edit(id, event.map(Value::from), json!(before));
            }
        }
        after
    }
    fn color(&mut self, vui: &mut egui::Ui, id: &str) {
        let [r, g, b, a] = self.value(id).as_color().unwrap_or([1.0; 4]);
        let color = Srgba::new(r, g, b, a);
        let alpha = id.starts_with("gradient_");
        let label = self.e.def().and_then(|d| d.param(id)).map_or(id, |d| crate::i18n::I18N.t(crate::i18n::lang(), d.label));
        let key = format!("graphics.prop.{id}");
        // The picker in the popover is its own node: under the well's key a click by key could land in it.
        let picker_key = format!("{key}.picker");
        let out = ColorPopover::new(label.to_owned(), Bind::given(PickedColor::rgb(color)))
            .automation_key(key)
            .picker(move |picker| picker.alpha(alpha).automation_key(picker_key.clone()))
            .show(vui);
        self.picker_open |= out.open;
        let current = json!(color_hex(color.to_rgba().0, alpha));
        for event in out.events {
            self.edit(id, event.map(|picked| json!(color_hex(picked.color.to_rgba().0, alpha))), current.clone());
        }
    }
    /// Draw a combo box for a choice parameter, register it for automation and emit the selected
    /// index through `Ctx::set` when it changes. An out-of-range current value displays as an
    /// empty selection.
    fn choice(&mut self, ui: &mut egui::Ui, id: &str, label: &str, opts: &[&str]) {
        self.select(ui, id, label, opts, |select| select);
    }

    /// A choice among a row's other controls (a stroke's position after its colour and width): fitted to the choice it
    /// shows, as production's, so the row keeps its controls on one line.
    fn choice_in(&mut self, ui: &mut egui::Ui, id: &str, label: &str, opts: &[&str]) {
        self.select(ui, id, label, opts, |select| select.look(craft::ui::pickers::SelectLook::Fitted).sizing(Sizing::Content));
    }

    fn select(&mut self, ui: &mut egui::Ui, id: &str, label: &str, opts: &[&str], look: impl for<'s> FnOnce(Select<'s, u32>) -> Select<'s, u32>) {
        let current = match self.value(id) {
            ParamValue::Choice(value) => value,
            _ => 0,
        };
        let entries: Vec<_> =
            opts.iter().enumerate().map(|(index, name)| Entry::new(index as u32, crate::i18n::I18N.t(crate::i18n::lang(), name).to_owned())).collect();
        let out = look(Select::new(label.to_owned(), Bind::given(current), &entries)).automation_key(format!("graphics.prop.{id}")).show(ui);
        for event in out.events {
            self.edit(id, event.map(Value::from), json!(current));
        }
    }
}

/// The rows of a property section: under its title, past the disclosure, as production lined a section's labels up
/// with its title. Every section of the Properties panel shows its rows through it.
pub(crate) fn section_rows(ui: &mut egui::Ui, mut body: impl FnMut(&mut egui::Ui)) {
    Stack::new().indent(2).fill_width().show(ui, |ui, _| body(ui));
}

/// A section of the Properties panel titled `title`. Production's property sections, Layers among them, are panel
/// sections under a rule, their titles one heading size, taller than its section buttons.
pub(crate) fn property_section<'a>(title: String) -> Section<'a> {
    Section::new(title).strength(craft::ui::sections::HeaderStrength::Strong)
}

fn show_section(ui: &mut egui::Ui, app: &mut FilmcraftApp, name: &str, mut body: impl FnMut(&mut egui::Ui)) {
    let key = format!("gfx:{name}");
    let mut open = !app.ui.collapsed_fx.contains(&key);
    property_section(crate::i18n::I18N.t(crate::i18n::lang(), name).to_owned())
        .automation_key(format!("graphics.section.{}", name.replace(' ', "")))
        .open(Bind::bound(&mut open))
        .show(ui, |ui, _| section_rows(ui, &mut body));
    if open {
        app.ui.collapsed_fx.retain(|item| item != &key);
    } else if !app.ui.collapsed_fx.contains(&key) {
        app.ui.collapsed_fx.push(key);
    }
}

const LAYER_NAME: ColumnKey = ColumnKey::new("name");
const LAYER_VISIBLE: ColumnKey = ColumnKey::new("visible");
fn layer_lists_id() -> egui::Id {
    egui::Id::unique("graphics.layer-list.focus-targets")
}

fn register_layer_list(app: &FilmcraftApp, ctx: &egui::Context, id: egui::Id, clip: u64) {
    let project = std::sync::Arc::downgrade(&app.session.project_instance);
    let epoch = app.session.document_epoch;
    let sequence = app.session.state.active_sequence.map(|sequence| sequence.0);
    ctx.data_mut(|data| {
        let key = layer_lists_id();
        let mut targets = data.get_temp::<Vec<(egui::Id, u64, u64, Option<u64>, std::sync::Weak<()>)>>(key).unwrap_or_default();
        targets.retain(|(_, _, _, _, owner)| owner.strong_count() > 0);
        targets.retain(|(known, _, _, _, _)| *known != id);
        targets.push((id, clip, epoch, sequence, project));
        if targets.len() > 2 {
            targets.remove(0);
        }
        data.insert_temp(key, targets);
    });
}

/// Handle the native/menu Select All route only when a live graphics layer list owns focus.
pub(crate) fn select_all_focused_layer_list(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<bool, String> {
    if app.engine_call
        || app.ui.mode != crate::state::Mode::Edit
        || !matches!(app.ui.focused, crate::dock::PanelKind::Properties | crate::dock::PanelKind::EssentialGraphics)
    {
        return Ok(false);
    }
    let project = std::sync::Arc::downgrade(&app.session.project_instance);
    let epoch = app.session.document_epoch;
    let sequence = app.session.state.active_sequence.map(|sequence| sequence.0);
    let targets = ctx.data(|data| data.get_temp::<Vec<(egui::Id, u64, u64, Option<u64>, std::sync::Weak<()>)>>(layer_lists_id())).unwrap_or_default();
    let Some((_, clip, _, _, _)) = targets.into_iter().find(|(id, _, target_epoch, target_sequence, owner)| {
        std::sync::Weak::ptr_eq(owner, &project) && *target_epoch == epoch && *target_sequence == sequence && craft::ui::runtime::focus::is_focused(ctx, *id)
    }) else {
        return Ok(false);
    };
    let Some((active_clip, item)) = selected_graphic(app) else { return Ok(false) };
    if active_clip.0 != clip {
        return Ok(false);
    }
    let layers: Vec<usize> = layer_indices(&item.effects).into_iter().enumerate().map(|(layer, _)| layer).collect();
    app.session.execute("graphics.selectLayer", json!({"clip": clip, "layers": layers, "preserveSelection": true})).map_err(|error| error.to_string())?;
    Ok(true)
}

struct LayerRows {
    order: Vec<usize>,
    names: Vec<String>,
    visible: Vec<bool>,
    text: Vec<bool>,
}

#[derive(Clone)]
struct LayerListSelection {
    clip: u64,
    structure: Vec<u64>,
    epoch: u64,
    owner_revision: u64,
    sequence: Option<u64>,
    project: std::sync::Weak<()>,
    selection: Selection<usize>,
}

fn layer_selection_id(ui: &egui::Ui) -> egui::Id {
    ui.make_persistent_id(("gfx-props", "graphics-layer-list-selection"))
}

impl DisplayOrder<usize> for LayerRows {
    fn len(&self) -> usize {
        self.order.len()
    }
    fn key(&self, at: usize) -> usize {
        self.order.get(at).copied().unwrap_or_default()
    }
    fn index_of(&self, key: &usize) -> Option<usize> {
        self.order.iter().position(|item| item == key)
    }
    fn text(&self, at: usize) -> Option<std::borrow::Cow<'_, str>> {
        self.order.get(at).and_then(|index| self.names.get(*index)).map(|name| std::borrow::Cow::Borrowed(name.as_str()))
    }
}

impl ItemSource<usize> for LayerRows {
    fn toggled(&self, at: usize, column: &ColumnKey) -> bool {
        *column == LAYER_VISIBLE && self.order.get(at).and_then(|index| self.visible.get(*index)).copied().unwrap_or(false)
    }
}

fn layers_section(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, sel: Option<usize>, selection_id: egui::Id) {
    let indices = layer_indices(&it.effects);
    let rows = LayerRows {
        order: (0..indices.len()).rev().collect(),
        names: indices.iter().enumerate().map(|(layer, index)| layer_display_name(&it.effects[*index], layer)).collect(),
        visible: indices.iter().map(|index| it.effects[*index].enabled).collect(),
        text: indices.iter().map(|index| it.effects[*index].effect == graphic::TEXT_LAYER).collect(),
    };
    let key = "gfx:Layers".to_owned();
    let mut open = !app.ui.collapsed_fx.contains(&key);
    let mut commands: Vec<(&str, Value)> = Vec::new();
    // The engine owns selected layers. The list keeps its lead and range anchor locally so a
    // second Shift gesture extends the original range while both inspectors mirror the same set.
    let selected: Vec<usize> = app.session.state.graphic_layers.iter().copied().filter(|layer| *layer < indices.len()).collect();
    let structure: Vec<u64> = indices.iter().map(|index| it.effects[*index].layer.as_ref().map_or(0, |layer| layer.uid)).collect();
    let epoch = app.session.document_epoch;
    let owner_revision = app.session.graphic_layer_owner_revision;
    let sequence = app.session.state.active_sequence.map(|sequence| sequence.0);
    let project = std::sync::Arc::downgrade(&app.session.project_instance);
    let saved = ui.ctx().data(|data| data.get_temp::<LayerListSelection>(selection_id));
    let mut selection = match saved {
        Some(saved)
            if std::sync::Weak::ptr_eq(&saved.project, &project)
                && saved.clip == clip.0
                && saved.structure == structure
                && saved.epoch == epoch
                && saved.owner_revision == owner_revision
                && saved.sequence == sequence
                && saved.selection.items == selected =>
        {
            saved.selection
        }
        _ => {
            let lead = selected.first().copied();
            Selection::new(selected.clone(), lead, lead)
        }
    };
    let previous = selection.clone();
    let mut toggles = Vec::new();
    let mut clear_strip_clicked = false;
    property_section(tl!("Layers").to_string()).automation_key("graphics.section.Layers").open(Bind::bound(&mut open)).show(ui, |ui, _| {
        // The layer tools stand in a row under the title, over the list, as production's.
        section_rows(ui, |ui| {
            // The layer tools, as the align row and the text style row, are a strip of tool icons: the tool glyph.
            Row::new().show(ui, |ui, _| {
                for (glyph, key, label, command, params) in [
                    ("text", "NewTextLayer", tl!("New Text Layer"), "graphics.newText", json!({"clip": clip.0, "text": "New Text"})),
                    ("rectangle", "NewRectangle", tl!("New Rectangle"), "graphics.newShape", json!({"clip": clip.0, "shape": "rectangle"})),
                    ("circle", "NewEllipse", tl!("New Ellipse"), "graphics.newShape", json!({"clip": clip.0, "shape": "ellipse", "size": [200, 200]})),
                ] {
                    if IconButton::new(IconSpec::svg(IconId::new(glyph)))
                        .label(label.to_owned())
                        .glyphs(GlyphRole::Tool)
                        .automation_key(format!("graphics.{key}"))
                        .show(ui)
                        .clicked()
                    {
                        commands.push((command, params));
                    }
                }
                if let Some(layer) = sel {
                    for (glyph, to, label) in [("arrow_up", "forward", tl!("Bring Forward")), ("arrow_down", "backward", tl!("Send Backward"))] {
                        if IconButton::new(IconSpec::svg(IconId::new(glyph)))
                            .label(label.to_owned())
                            .glyphs(GlyphRole::Tool)
                            .automation_key(format!("graphics.arrange.{to}"))
                            .show(ui)
                            .clicked()
                        {
                            commands.push(("graphics.arrangeLayer", json!({"clip": clip.0, "layer": layer, "to": to})));
                        }
                    }
                    if IconButton::new(IconSpec::svg(IconId::new("trash")))
                        .label(tl!("Delete Layer"))
                        .glyphs(GlyphRole::Tool)
                        .automation_key("graphics.deleteLayer")
                        .show(ui)
                        .clicked()
                    {
                        commands.push(("graphics.deleteLayer", json!({"clip": clip.0, "layer": layer})));
                    }
                }
            });
            let columns = vec![
                ColumnSpec::new(LAYER_NAME, "", ColumnWidth::fill(1.0)),
                ColumnSpec::toggle(LAYER_VISIBLE, "", ToggleColumn::default().automation_part("visible")).icon(IconId::new("eye")),
            ];
            let out = List::new(tl!("Layers"))
                .automation_key("graphics.layers.list")
                .header(false)
                .natural_height(false)
                .min_rows((rows.order.len().min(5) + 1) as u16)
                .max_rows(6)
                .allow_empty(true)
                .select(SelectMode::Multi)
                .columns(columns)
                .selection(Bind::bound(&mut selection))
                .show_items(ui, &rows, &mut |layer, icx| {
                    let name = rows.names.get(*layer).cloned().unwrap_or_default();
                    let on = rows.visible.get(*layer).copied().unwrap_or(false);
                    let text = rows.text.get(*layer).copied().unwrap_or(false);
                    ListRow::new(name)
                        .layer(true)
                        .cells(icx.cells())
                        .state(icx.row.clone())
                        .lead_text(if text { "T" } else { "◆" }, "◆")
                        // A hidden layer shows its struck eye at rest, as production's.
                        .toggle(ToggleCell::eye(LAYER_VISIBLE, on).always_visible())
                        .automation_key(format!("graphics.layers.{layer}"))
                });
            register_layer_list(app, ui.ctx(), out.response.id, clip.0);
            let clear_label = tl!("Clear layer selection");
            let clear_response =
                ui.add_sized(egui::vec2(out.response.rect.width(), ui.spacing().interact_size.y), egui::Button::new("").frame_when_inactive(false));
            clear_response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, clear_response.enabled(), clear_label));
            clear_response.ctx.accesskit_node_builder(clear_response.id, |node| {
                node.set_author_id("graphics.layers.clearSelection".to_owned());
            });
            clear_strip_clicked = clear_response.clicked();
            for event in out.events {
                if let CollectionEvent::Toggle(edit) = event {
                    toggles.push(edit);
                }
            }
        });
    });
    if clear_strip_clicked {
        selection = Selection::default();
    }
    if open {
        app.ui.collapsed_fx.retain(|item| item != &key);
    } else if !app.ui.collapsed_fx.contains(&key) {
        app.ui.collapsed_fx.push(key);
    }
    if selection != previous {
        commands.push(("graphics.selectLayer", json!({"clip": clip.0, "layers": selection.items, "preserveSelection": true})));
    }
    ui.ctx().data_mut(|data| {
        data.insert_temp(selection_id, LayerListSelection { clip: clip.0, structure, epoch, owner_revision, sequence, project, selection: selection.clone() })
    });
    for (command, params) in commands {
        if let Err(error) = app.session.execute(command, params) {
            app.ui.status = error.to_string();
        }
    }
    for event in toggles {
        // A toggle cell is one discrete commit: one `graphics.set` per landed toggle.
        let Some(cell) = event.landed() else { continue };
        let params = json!({"clip": clip.0, "layer": cell.key, "props": {"enabled": cell.on}});
        if let Err(error) = app.session.execute("graphics.set", params) {
            app.ui.status = error.to_string();
        }
    }
}

/// Collects the unlocked selected graphics whose layer matches the one shown in Properties (#4625).
fn property_targets(app: &FilmcraftApp, it: &TrackItem, l: usize) -> Vec<u64> {
    let mut ids = Vec::new();
    let layer_kind = |it: &TrackItem| layer_indices(&it.effects).get(l).and_then(|&i| it.effects.get(i)).map(|e| e.effect.clone());
    let (Some(q), Some(kind)) = (app.session.active_sequence(), layer_kind(it)) else { return ids };
    for &c in &app.session.state.selection {
        let Some((track, other)) = q.find_item(c) else { continue };
        if !ids.contains(&c.0) && q.track(track).is_some_and(|t| !t.locked) && is_graphic_clip(app, c) && layer_kind(other).as_ref() == Some(&kind) {
            ids.push(c.0);
        }
    }
    ids
}

pub fn properties(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let selection_id = layer_selection_id(ui);
    let mut bui = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("gfx-props"));
    bui.set_clip_rect(rect);
    let Some((clip, it)) = selected_graphic(app) else {
        bui.ctx().data_mut(|data| data.remove::<LayerListSelection>(selection_id));
        Inspector::new(tl!("Properties"))
            .empty(tl!("Select a graphic clip, or use the Type tool (T) on the Program monitor"))
            .empty_action(NoticeAction::command("graphics.createNew").part("createNew"))
            .show(&mut bui, |_, _| {});
        return;
    };
    let ph = app.session.playhead();
    let mt = it.effect_time_at(ph.clamp(it.start, it.end() - Tick(1)));
    let idx = layer_indices(&it.effects);
    let sel = app.session.state.graphic_layers.first().copied().filter(|l| *l < idx.len());
    let group = sel.filter(|_| app.session.state.selection.len() > 1).map(|l| property_targets(app, &it, l));
    let mut actions: Vec<(String, Value)> = Vec::new();
    let [r, g, b] = app.session.prefs.labels.rgb(it.label);
    // An inspector leaves its inset to its host: the docked Properties pads it by the panel padding, as production
    // kept its header and rows in from the panel's edges.
    craft::ui::layout_components::Stack::new().pad(craft::ui::contract::Pad::Regular).sizing(craft::ui::contract::Sizing::Fill).show(&mut bui, |bui, _| {
        Inspector::new(tl!("Properties"))
            .target(clip.0)
            .header(it.name.clone())
            .icon(IconSpec::swatch(Srgba::rgb(f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0)))
            .show(bui, |ui, _| {
                // One label column for the whole inspector, so the values line up under every section.
                FieldGroup::new(tl!("Properties")).labels(LabelScheme::Inspector).show(ui, |ui, _| {
                    // ---- layers (front first)
                    layers_section(app, ui, clip, &it, sel, selection_id);
                    // ---- template properties (a graphic made from a graphics template)
                    crate::panels::graphics_templates::template_controls(app, ui, clip, &it, mt);
                    let Some(l) = sel else {
                        crate::panels::graphics_templates::responsive_time(app, ui, clip, &it);
                        craft::ui::display::Text::new(tl!("Select a layer to edit its properties.")).shade(craft::ui::display::Shade::Faint).show(ui);
                        return;
                    };
                    let e = &it.effects[idx[l]];
                    // a Type-tool selection in this layer: character properties apply to the selected characters
                    let range = session::selection(app, clip.0, l);
                    let mut cx = Ctx { clip, layer: l, eidx: idx[l], e, mt, actions: Vec::new(), edits: Vec::new(), range, picker_open: false };
                    crate::panels::graphics_templates::responsive_position(app, ui, clip, &it, l);
                    // ---- align and transform
                    show_section(ui, app, "Align and Transform", |ui| {
                        Row::new().show(ui, |ui, _| {
                            for (how, glyph, tip) in [
                                ("left", "align_edge_left", tl!("Align Left")),
                                ("hcenter", "align_edge_hcenter", tl!("Align Center Horizontally")),
                                ("right", "align_edge_right", tl!("Align Right")),
                                ("top", "align_edge_top", tl!("Align Top")),
                                ("vcenter", "align_edge_vcenter", tl!("Align Center Vertically")),
                                ("bottom", "align_edge_bottom", tl!("Align Bottom")),
                            ] {
                                if IconButton::new(IconSpec::svg(IconId::new(glyph)))
                                    .label(tip.to_owned())
                                    .glyphs(GlyphRole::Tool)
                                    .automation_key(format!("graphics.align.{how}"))
                                    .show(ui)
                                    .clicked()
                                {
                                    cx.actions.push(("graphics.align".into(), json!({"clip": clip.0, "align": how})));
                                }
                            }
                            for (glyph, axis, tip) in [
                                ("distribute_horizontal", "horizontal", tl!("Distribute Horizontally")),
                                ("distribute_vertical", "vertical", tl!("Distribute Vertically")),
                            ] {
                                if IconButton::new(IconSpec::svg(IconId::new(glyph)))
                                    .label(tip.to_owned())
                                    .glyphs(GlyphRole::Tool)
                                    .automation_key(format!("graphics.distribute.{axis}"))
                                    .show(ui)
                                    .clicked()
                                {
                                    cx.actions.push((
                                        "graphics.distribute".into(),
                                        json!({"clip": clip.0, "axis": axis, "layers": (0..idx.len()).collect::<Vec<_>>()}),
                                    ));
                                }
                            }
                        });
                        cx.point(ui, tl!("Position"), "position");
                        cx.point(ui, tl!("Anchor point"), "anchor");
                        cx.number(ui, tl!("Scale"), NumericSpec { id: "scale", speed: 0.5, range: (0.0, 100_000.0), decimals: 0, unit: " %" });
                        cx.number(ui, tl!("Rotation"), NumericSpec { id: "rotation", speed: 0.5, range: (-36_000.0, 36_000.0), decimals: 1, unit: " °" });
                        cx.number(ui, tl!("Opacity"), NumericSpec { id: "opacity", speed: 0.5, range: (0.0, 100.0), decimals: 0, unit: " %" });
                    });
                    // ---- text
                    if e.effect == graphic::TEXT_LAYER {
                        let key = "gfx:Text".to_owned();
                        let mut open = !app.ui.collapsed_fx.contains(&key);
                        let mut wrench = false;
                        property_section(tl!("Text").to_string())
                            .automation_key("graphics.section.Text")
                            .open(Bind::bound(&mut open))
                            .controls(|ui, _| {
                                wrench |= IconButton::new(IconSpec::svg(IconId::new("wrench")))
                                    .label(tl!("Text Properties"))
                                    .tooltip(craft::ui::contract::TooltipSpec::new(tl!("Text Properties")))
                                    .size(ControlSize::Sm)
                                    .automation_key("graphics.textProperties")
                                    .show(ui)
                                    .clicked();
                            })
                            // the rows under the title, past the disclosure, as the other sections' (show_section)
                            .show(ui, |ui, _| {
                                Stack::new().indent(2).fill_width().show(ui, |ui, _| {
                                    // source text (multi-line), committed as it is typed; it spans the section and grows
                                    // with its text, as production's
                                    let s = match pv(e, "text", mt) {
                                        ParamValue::Text(s) => s,
                                        _ => String::new(),
                                    };
                                    let text = TextField::new(tl!("Source Text"), Bind::given(s.clone()))
                                        .lines(2)
                                        .max_lines(usize::MAX)
                                        .sizing(craft::ui::contract::Sizing::FillWidth)
                                        .automation_key("graphics.sourceText")
                                        .show(ui);
                                    for event in text.events {
                                        let value = event.value().cloned().unwrap_or_else(|| s.clone());
                                        cx.edits.push((event.map(Value::from), "graphics.setText".into(), json!({"clip": clip.0, "layer": l, "text": value})));
                                    }
                                    let family = match cx.value("font") {
                                        ParamValue::Text(f) => f,
                                        _ => String::new(),
                                    };
                                    let style = match cx.value("font_style") {
                                        ParamValue::Text(f) => f,
                                        _ => String::new(),
                                    };
                                    Field::new(tl!("Font")).show(ui, |ui, _| {
                                        let out = FontPicker::new(tl!("Font"), Bind::given(family.clone()), Catalog::global())
                                            .automation_key("graphics.prop.font")
                                            .show(ui);
                                        for event in out.edit.events {
                                            cx.edit("font", event.map(Value::from), json!(family));
                                        }
                                    });
                                    let mut styles = Vec::new();
                                    for name in Catalog::global()
                                        .styles(&family)
                                        .into_iter()
                                        .map(|face| face.style)
                                        .chain(["Bold", "Italic", "Bold Italic"].into_iter().map(String::from))
                                    {
                                        if !styles.contains(&name) {
                                            styles.push(name);
                                        }
                                    }
                                    // The layer's own style is always an entry, so a missing family's menu still names it
                                    // ("Regular"), as production's.
                                    if !style.is_empty() && !styles.contains(&style) {
                                        styles.insert(0, style.clone());
                                    }
                                    let entries: Vec<_> = styles.into_iter().map(|name| Entry::new(name.clone(), name)).collect();
                                    Field::new(tl!("Font Style")).show(ui, |ui, _| {
                                        let out = Select::new(tl!("Font Style"), Bind::given(style.clone()), &entries)
                                            .automation_key("graphics.prop.font_style")
                                            .show(ui);
                                        for event in out.events {
                                            cx.edit("font_style", event.map(Value::from), json!(style));
                                        }
                                    });
                                    cx.number(ui, tl!("Font Size"), NumericSpec { id: "size", speed: 0.5, range: (1.0, 2000.0), decimals: 0, unit: "" });
                                    let align = match pv(e, "align", mt) {
                                        ParamValue::Choice(c) => c,
                                        _ => 0,
                                    };
                                    let alignments = [
                                        Entry::new(0_u32, tl!("Left Align Text")).icon(IconId::new("align_left")).key("0"),
                                        Entry::new(1_u32, tl!("Center Align Text")).icon(IconId::new("align_center")).key("1"),
                                        Entry::new(2_u32, tl!("Right Align Text")).icon(IconId::new("align_right")).key("2"),
                                        Entry::new(3_u32, tl!("Justify")).icon(IconId::new("align_justify")).key("3"),
                                    ];
                                    Field::new(tl!("Alignment")).show(ui, |ui, _| {
                                        let out = Segmented::new(tl!("Alignment"), Bind::given(align), &alignments)
                                            .size(ControlSize::Sm)
                                            .automation_key("graphics.prop.align")
                                            .show(ui);
                                        for event in out.events {
                                            cx.edit("align", event.map(Value::from), json!(align));
                                        }
                                    });
                                    cx.number(
                                        ui,
                                        tl!("Tracking"),
                                        NumericSpec { id: "tracking", speed: 1.0, range: (-1000.0, 10_000.0), decimals: 0, unit: "" },
                                    );
                                    cx.number(ui, tl!("Leading"), NumericSpec { id: "leading", speed: 0.5, range: (-5000.0, 5000.0), decimals: 0, unit: "" });
                                    cx.number(
                                        ui,
                                        tl!("Baseline Shift"),
                                        NumericSpec { id: "baseline_shift", speed: 0.5, range: (-5000.0, 5000.0), decimals: 0, unit: "" },
                                    );
                                    Field::new(tl!("Orientation")).show(ui, |ui, _| {
                                        cx.check(ui, "vertical", tl!("Vertical Text"));
                                    });
                                    cx.number(
                                        ui,
                                        tl!("Text Box Width"),
                                        NumericSpec { id: "box_width", speed: 2.0, range: (0.0, 100_000.0), decimals: 0, unit: "" },
                                    );
                                    cx.number(
                                        ui,
                                        tl!("Text Box Height"),
                                        NumericSpec { id: "box_height", speed: 2.0, range: (0.0, 100_000.0), decimals: 0, unit: "" },
                                    );
                                    let caps = cx.caps();
                                    Field::new(tl!("Style")).show(ui, |ui, _| {
                                        Row::new().show(ui, |ui, _| {
                                            for (id, node, glyph, label, on, cap) in [
                                                ("faux_bold", "faux_bold", "text_bold", tl!("Faux Bold"), cx.flag("faux_bold"), 0),
                                                ("faux_italic", "faux_italic", "text_italic", tl!("Faux Italic"), cx.flag("faux_italic"), 0),
                                                ("caps", "all_caps", "text_all_caps", tl!("All Caps"), caps == 1, 1),
                                                ("caps", "small_caps", "text_small_caps", tl!("Small Caps"), caps == 2, 2),
                                                ("underline", "underline", "text_underline", tl!("Underline"), cx.flag("underline"), 0),
                                                ("strikethrough", "strikethrough", "text_strikethrough", tl!("Strikethrough"), cx.flag("strikethrough"), 0),
                                            ] {
                                                let out = ToggleButton::new(label, Bind::given(on))
                                                    .icon(IconSpec::svg(IconId::new(glyph)))
                                                    .icon_only()
                                                    .glyphs(GlyphRole::Tool)
                                                    .automation_key(format!("graphics.prop.{node}"))
                                                    .show(ui);
                                                for event in out.edit.events {
                                                    if cap == 0 {
                                                        cx.edit(id, event.map(Value::from), json!(on));
                                                    } else {
                                                        cx.edit(id, event.map(|value| json!(if value { cap } else { 0 })), json!(caps));
                                                    }
                                                }
                                            }
                                        });
                                    });
                                    Field::new(tl!("OpenType")).show(ui, |ui, _| {
                                        Row::new().show(ui, |ui, _| {
                                            cx.check(ui, "kerning", tl!("Kerning"));
                                            cx.check(ui, "ligatures", tl!("Ligatures"));
                                        });
                                    });
                                });
                            });
                        if open {
                            app.ui.collapsed_fx.retain(|item| item != &key);
                        } else if !app.ui.collapsed_fx.contains(&key) {
                            app.ui.collapsed_fx.push(key);
                        }
                        if wrench {
                            super::text_properties::open(app, ui.ctx(), clip.0, l, e, mt);
                        }
                    }
                    if e.effect == graphic::SHAPE_LAYER {
                        show_section(ui, app, "Shape", |ui| {
                            Field::new(tl!("Shape")).show(ui, |ui, _| {
                                cx.choice(ui, "shape", tl!("Shape"), graphic::SHAPE_OPTS);
                            });
                            cx.point(ui, tl!("Size"), "size");
                            cx.number(ui, tl!("Corner Radius"), NumericSpec { id: "corner_radius", speed: 0.5, range: (0.0, 10_000.0), decimals: 0, unit: "" });
                            cx.number(ui, tl!("Polygon Sides"), NumericSpec { id: "sides", speed: 0.05, range: (3.0, 64.0), decimals: 0, unit: "" });
                        });
                    }
                    // ---- appearance
                    show_section(ui, app, "Appearance", |ui| {
                        let mut fill_on = cx.value("fill").as_bool().unwrap_or(false);
                        Field::new(tl!("Fill")).show(ui, |ui, _| {
                            Row::new().show(ui, |ui, _| {
                                fill_on = cx.check(ui, "fill", "");
                                cx.color(ui, "fill_color");
                                if fill_on {
                                    cx.choice_in(ui, "fill_kind", tl!("Fill Type"), graphic::FILL_KIND_OPTS);
                                }
                            });
                        });
                        let fill_kind = match pv(e, "fill_kind", mt) {
                            ParamValue::Choice(c) => c,
                            _ => 0,
                        };
                        // A switched part's own rows stand indented under it, so they read as its rows, not the section's.
                        if fill_on && fill_kind == 1 {
                            Stack::new().indent(1).fill_width().show(ui, |ui, _| {
                                Field::new(tl!("Gradient")).show(ui, |ui, _| {
                                    Row::new().show(ui, |ui, _| {
                                        cx.color(ui, "gradient_start");
                                        cx.color(ui, "gradient_end");
                                    });
                                });
                                cx.number(
                                    ui,
                                    tl!("Angle"),
                                    NumericSpec { id: "gradient_angle", speed: 0.5, range: (-3600.0, 3600.0), decimals: 0, unit: " °" },
                                );
                                cx.number(
                                    ui,
                                    tl!("Gradient Position"),
                                    NumericSpec { id: "gradient_offset", speed: 0.5, range: (-100.0, 100.0), decimals: 0, unit: " %" },
                                );
                            });
                        }
                        for (on, col, w, kind, label, width_label, type_label) in [
                            ("stroke", "stroke_color", "stroke_width", "stroke_type", tl!("Stroke"), tl!("Stroke Width"), tl!("Stroke Type")),
                            ("stroke2", "stroke2_color", "stroke2_width", "stroke2_type", tl!("Stroke 2"), tl!("Stroke 2 Width"), tl!("Stroke 2 Type")),
                        ] {
                            Field::new(label.to_owned()).show(ui, |ui, _| {
                                Row::new().show(ui, |ui, _| {
                                    cx.check(ui, on, "");
                                    cx.color(ui, col);
                                    cx.number_in(ui, width_label, NumericSpec { id: w, speed: 0.2, range: (0.0, 1000.0), decimals: 1, unit: "" });
                                    cx.choice_in(ui, kind, type_label, graphic::STROKE_OPTS);
                                });
                            });
                        }
                        let mut bg = cx.value("background").as_bool().unwrap_or(false);
                        Field::new(tl!("Background")).show(ui, |ui, _| {
                            Row::new().show(ui, |ui, _| {
                                bg = cx.check(ui, "background", "");
                                cx.color(ui, "background_color");
                            });
                        });
                        if bg {
                            Stack::new().indent(1).fill_width().show(ui, |ui, _| {
                                cx.number(
                                    ui,
                                    tl!("Opacity"),
                                    NumericSpec { id: "background_opacity", speed: 0.5, range: (0.0, 100.0), decimals: 0, unit: " %" },
                                );
                                cx.number(ui, tl!("Size"), NumericSpec { id: "background_size", speed: 0.5, range: (0.0, 1000.0), decimals: 0, unit: "" });
                                cx.number(
                                    ui,
                                    tl!("Corner Radius"),
                                    NumericSpec { id: "background_radius", speed: 0.5, range: (0.0, 1000.0), decimals: 0, unit: "" },
                                );
                            });
                        }
                        let mut sh = cx.value("shadow").as_bool().unwrap_or(false);
                        Field::new(tl!("Shadow")).show(ui, |ui, _| {
                            Row::new().show(ui, |ui, _| {
                                sh = cx.check(ui, "shadow", "");
                                cx.color(ui, "shadow_color");
                            });
                        });
                        if sh {
                            Stack::new().indent(1).fill_width().show(ui, |ui, _| {
                                cx.number(ui, tl!("Opacity"), NumericSpec { id: "shadow_opacity", speed: 0.5, range: (0.0, 100.0), decimals: 0, unit: " %" });
                                cx.number(
                                    ui,
                                    tl!("Angle"),
                                    NumericSpec { id: "shadow_angle", speed: 0.5, range: (-36_000.0, 36_000.0), decimals: 0, unit: " °" },
                                );
                                cx.number(ui, tl!("Distance"), NumericSpec { id: "shadow_distance", speed: 0.5, range: (0.0, 1000.0), decimals: 0, unit: "" });
                                cx.number(ui, tl!("Size"), NumericSpec { id: "shadow_size", speed: 0.5, range: (0.0, 1000.0), decimals: 0, unit: "" });
                                cx.number(ui, tl!("Blur"), NumericSpec { id: "shadow_blur", speed: 0.5, range: (0.0, 1000.0), decimals: 0, unit: "" });
                            });
                        }
                    });
                    actions.append(&mut cx.actions);
                    let picker_open = cx.picker_open;
                    for (event, command, mut params) in cx.edits {
                        // Bulk properties skip all locked clips, even the one supplying the displayed value.
                        // Character styles for a Type-tool selection stay on their own clip.
                        if command == "graphics.set"
                            && let Some(targets) = &group
                        {
                            if targets.is_empty() {
                                crate::value_edit::track(app, &event);
                                continue;
                            }
                            if targets.as_slice() != [clip.0]
                                && let Some(object) = params.as_object_mut()
                            {
                                object.remove("clip");
                                object.insert("clips".into(), json!(targets));
                            }
                        }
                        // A style button pressed on the selected characters leaves the text session going:
                        // the text editor takes the keyboard back, so the selection keeps extending. An open
                        // colour picker keeps it: taking it would close the picker under the user's edit.
                        if command == "graphics.setCharStyle"
                            && !picker_open
                            && let Some(edit) = app.ui.gfx_edit.as_mut()
                        {
                            edit.focus = true;
                            edit.focus_passes = 0;
                        }
                        if let Err(error) = crate::value_edit::run(app, &event, &command, params, &format!("graphics:{}:{}", clip.0, l)) {
                            app.ui.status = error;
                        }
                    }
                });
            });
    });
    for (command, params) in actions {
        if let Err(error) = app.session.execute(&command, params) {
            app.ui.status = error.to_string();
        }
    }
}

pub(crate) fn clear_layer_selection_cache(ui: &egui::Ui) {
    let selection_id = layer_selection_id(ui);
    ui.ctx().data_mut(|data| data.remove::<LayerListSelection>(selection_id));
}

#[cfg(test)]
mod tests {
    use filmcraft_geom::Vec2;
    use filmcraft_project::graphic_design::{CharStyle, LayerExtra, apply_char_style};

    use super::*;

    /// With text selected, the Properties controls show the selected characters' own style, not the
    /// layer's (which an edit with a selection leaves unchanged), so the Fill colour and the RGB
    /// fields follow the change (#1996).
    #[test]
    fn controls_read_the_selected_characters_style() {
        let mut e = graphic::new_text_layer("Night Drive", Vec2::new(100.0, 100.0), 72.0);
        let (layer_fill, layer_size) = (pv(&e, "fill_color", Tick(0)).as_color(), pv(&e, "size", Tick(0)).as_f64());
        assert!(layer_fill.is_some_and(|c| c != [1.0, 0.0, 0.0, 1.0]) && layer_size == Some(72.0), "{layer_fill:?} {layer_size:?}");
        let red = CharStyle {
            fill: Some([1.0, 0.0, 0.0, 1.0]),
            size: Some(120.0),
            faux_bold: Some(true),
            underline: Some(true),
            caps: Some(1),
            ..Default::default()
        };
        e.layer = Some(Box::new(LayerExtra { runs: apply_char_style(&[], 11, 6, 11, &red), ..Default::default() }));
        let cx = |range| Ctx { clip: ClipId(1), layer: 0, eidx: 0, e: &e, mt: Tick(0), actions: Vec::new(), edits: Vec::new(), range, picker_open: false };
        // "Drive" selected: its own colour, size and bold
        let sel = cx(Some((6, 11)));
        assert_eq!(sel.value("fill_color").as_color(), Some([1.0, 0.0, 0.0, 1.0]));
        assert_eq!(sel.value("size").as_f64(), Some(120.0));
        assert_eq!(sel.value("faux_bold").as_bool(), Some(true));
        // the Style row's buttons: T (bold), U and TT on, T (italic) and Tt off
        assert!(sel.flag("faux_bold") && sel.flag("underline") && !sel.flag("faux_italic"));
        assert_eq!(sel.caps(), 1);
        // a property the selection doesn't override, and the layer's position: the layer's values
        assert_eq!(sel.value("tracking").as_f64(), Some(0.0));
        assert_eq!(sel.value("position").as_vec2(), Some(Vec2::new(100.0, 100.0)));
        // "Night" selected, or nothing: the layer's colour and size
        for c in [cx(Some((0, 5))), cx(None)] {
            assert_eq!(c.value("fill_color").as_color(), layer_fill);
            assert_eq!(c.value("size").as_f64(), layer_size);
            assert!(!c.flag("faux_bold") && !c.flag("underline"));
            assert_eq!(c.caps(), 0);
        }
    }

    #[test]
    fn colour_hex_carries_alpha_only_when_asked_and_not_opaque() {
        assert_eq!(color_hex([255, 0, 16, 128], true), "#ff001080");
        assert_eq!(color_hex([255, 0, 16, 255], true), "#ff0010");
        assert_eq!(color_hex([255, 0, 16, 128], false), "#ff0010");
        // what the control writes parses back to the same half-transparent stop
        let c = filmcraft_color::parse_hex(&color_hex([255, 0, 0, 128], true)).unwrap_or_default();
        assert!((c[3] - 128.0 / 255.0).abs() < 1e-6 && c[0] == 1.0);
    }
}
