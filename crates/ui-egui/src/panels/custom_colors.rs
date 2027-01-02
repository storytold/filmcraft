//! Project-local custom palette and clip label application using the shared sRGB editor.
use crate::{
    FilmcraftApp,
    widgets::color_picker::{self, ColorEditorEvent, HostedColorEditor},
};
use craft::theme::variant::Tone;
use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
use craft::ui::dialog::{Dialog, DialogId, DialogResult, DialogStack, HeldAnswer, HeldOk, StackDialog, dialog_id};
use craft::ui::display::Text;
use craft::ui::sections::{DialogRole, FooterButton};
use filmcraft_project::HexColor;
use serde_json::json;
use std::sync::Arc;

/// Saved project swatches first, then custom colors already used in this sequence.
/// Keep saved order and bound the menu, including when loading hostile project data.
pub fn available(app: &FilmcraftApp) -> Vec<HexColor> {
    let mut colors = Vec::new();
    for color in app
        .session
        .project
        .custom_colors
        .iter()
        .copied()
        .chain(app.session.active_sequence().into_iter().flat_map(|s| &s.markers).filter_map(|m| m.custom_color))
        .chain(app.session.active_sequence().into_iter().flat_map(|s| s.all_tracks()).flat_map(|t| &t.items).filter_map(|i| i.custom_label_color))
        .chain(app.session.project.items.values().filter_map(|i| i.custom_label_color))
        .chain(
            app.session
                .state
                .source_item
                .and_then(|id| filmcraft_engine::clip_ops::source_view(&app.session, id))
                .into_iter()
                .flat_map(|v| v.markers)
                .filter_map(|m| m.custom_color),
        )
    {
        if !colors.contains(&color) {
            colors.push(color);
            if colors.len() == 64 {
                break;
            }
        }
    }
    colors
}

/// What the Add Custom Color dialog gives its colour to.
pub(crate) enum ColorFor {
    /// A label, with the label menu's params.
    Label(serde_json::Value),
    /// The open marker dialog.
    Marker(DialogId),
}

/// The menu items of the custom colours for the label menu under `prefix`.
pub(crate) fn items(app: &FilmcraftApp, params: &serde_json::Value, prefix: &str) -> Vec<craft::menu::Node> {
    use craft::keymap::CommandRef;
    use craft::menu::{Item, Node};

    let mut nodes = vec![Node::Separator];
    for color in available(app) {
        let hex = color.hex();
        let mut command = params.clone();
        command["label"] = json!(hex);
        let [r, g, b] = color.0;
        #[expect(clippy::disallowed_methods, reason = "the colour is data: a label colour the user saved")]
        let swatch = egui::Color32::from_rgb(r, g, b);
        nodes.push(Item::new(CommandRef::with_params("edit.label", command), name(app, color)).swatch(swatch).key(format!("{prefix}.custom.{hex}")).into());
    }
    // Manage Colors… comes before Add custom color…, as production's menu orders them.
    nodes.push(Item::new("colors.manageColors", tl!("Manage Colors…")).key(format!("{prefix}.manageColors")).into());
    nodes.push(Item::new(CommandRef::with_params("colors.addCustomColor", params.clone()), tl!("Add custom color…")).key(format!("{prefix}.addColor")).into());
    nodes
}

/// A project-owned colour editor whose answer is checked by the engine before closing.
pub struct AddCustomColorDialog {
    project: Arc<()>,
    target: ColorFor,
    /// The value the editor and the app-held system panel share.
    color: craft::color_ui::ui::PickedColor,
    /// The picker layout of the app's colour panel source, pushed by `poll`.
    layout: craft::color_ui::ui::ColorPickerLayout,
    /// What the last pass of the editor reported, for the hosted-panel driver.
    event: Option<ColorEditorEvent>,
    held: HeldAnswer<HexColor>,
    /// The editor asked the system panel to open: it does once, as production opened its panel with the editor.
    panel_asked: bool,
    /// Why the system panel could not open: the editor shows its inline picker with this line instead.
    panel_error: Option<String>,
}

impl AddCustomColorDialog {
    fn hex(&self) -> HexColor {
        color_picker::ColorDraft { color: self.color }.value()
    }

    /// The colour the editor holds now: what Add gives, which the marker or label does not have until then.
    pub fn value(&self) -> HexColor {
        self.hex()
    }

    fn key(&self) -> &'static str {
        match &self.target {
            ColorFor::Label(_) => "labelColor",
            ColorFor::Marker(_) => "markerColor",
        }
    }
}

impl HostedColorEditor for AddCustomColorDialog {
    fn poll(&mut self, app: &mut FilmcraftApp, _: &mut egui::Ui) -> Option<ColorEditorEvent> {
        self.layout = match self.panel_error {
            Some(_) => craft::color_ui::ui::ColorPickerLayout::Compact,
            None => app.color_panel.layout(),
        };
        if let Some(event) = self.event.take() {
            return Some(event);
        }
        // The system panel opens with the editor, as production's did; Choose Color brings it back.
        if !self.panel_asked && self.layout == craft::color_ui::ui::ColorPickerLayout::SystemPanel {
            self.panel_asked = true;
            return Some(ColorEditorEvent::Choose(self.color));
        }
        if let Some(color) = color_picker::take_panel_color(app)
            && color != self.color
        {
            self.color = color;
            self.held.clear_refusal();
        }
        None
    }

    fn panel_failed(&mut self, error: &str) {
        self.panel_error = Some(error.to_owned());
    }
}

impl StackDialog for AddCustomColorDialog {
    type Result = HexColor;

    fn id(&self) -> DialogId {
        dialog_id(self.key())
    }

    fn key(&self) -> Option<&str> {
        Some(AddCustomColorDialog::key(self))
    }

    fn held_state(&self) -> Option<HeldOk> {
        self.held.state()
    }

    fn confirm(&mut self, _: &egui::Context) -> Option<Self::Result> {
        if let Some(answer) = self.held.finish() {
            return Some(answer);
        }
        if !self.held.is_waiting() {
            self.held.file(self.hex());
        }
        None
    }

    fn show(&mut self, ui: &mut egui::Ui, _: &DialogStack) -> Option<DialogResult<Self::Result>> {
        if let Some(color) = self.held.finish() {
            return Some(DialogResult::Ok(color));
        }
        let key = self.key();
        let reason = self.held.refusal().map(|(reason, _)| reason.clone());
        // A label takes the colour at once; a marker's dialog only selects it until that dialog's OK.
        let (accept, accept_key) = match self.target {
            ColorFor::Label(_) => (tl!("Add and apply"), "apply"),
            ColorFor::Marker(_) => (tl!("Add color"), "add"),
        };
        // The colour the editor opens with is ready to add, as production's; its row read the accepting button, then
        // Cancel.
        let buttons = [
            FooterButton::new(accept, DialogRole::Accept).key(accept_key).enabled(!self.held.is_waiting()).stays_open(true).start_place(0),
            FooterButton::new(tl!("Cancel"), DialogRole::Cancel).key("cancel").start_place(1),
        ];
        // Production's was a plain modal: its bold heading at the start, no title bar, and nothing focused.
        let dialog = Dialog::new(tl!("Add Custom Color"))
            .automation_key(key)
            .buttons(buttons)
            .initial_focus(craft::ui::runtime::focus::Initial::Keep)
            .refusal(move || reason.clone());
        let shown = craft::ui::runtime::env::with_env(ui, plain_modal, |ui| {
            dialog.show(ui, |ui, _| {
                if let Some(error) = &self.panel_error {
                    Text::new(tlf!("System color picker unavailable: {error}", error)).tone(Tone::Bad).automation_key(format!("{key}.panelError")).show(ui);
                }
                let picker = color_picker::show(ui, key, &mut self.color, None, self.layout);
                if !picker.events.is_empty() {
                    self.held.clear_refusal();
                }
                if let Some(event) = ColorEditorEvent::of(&picker, self.color) {
                    self.event = Some(event);
                }
            })
        });
        if shown.output.picked == Some(0) && !self.held.is_waiting() {
            self.held.file(self.hex());
        }
        shown.output.result(|| self.hex())
    }
}

/// The look of production's plain egui modals (Add Custom Color, the Project Colors editor): a bold heading at the
/// start over the body, with no title bar, over the window dimmed behind it.
pub(crate) fn plain_modal(overrides: &mut craft::ui::runtime::env::Overrides) {
    overrides.values.set(craft::ui::dialog::DialogHeaderLook::Ruled);
    overrides.values.set(craft::ui::dialog::DialogTitleAlign::Start);
    overrides.values.set(craft::ui::style::ModalBackdrop::Shade(super::dialogs::MODAL_SHADE));
}

/// Open the Add Custom Color dialog for `for_`.
pub(crate) fn open_add(app: &mut FilmcraftApp, ctx: &egui::Context, for_: ColorFor) -> Result<serde_json::Value, String> {
    let parent = match &for_ {
        ColorFor::Marker(id) => Some(*id),
        ColorFor::Label(_) => None,
    };
    let host = super::dialogs::host(ctx);
    // A marker's editor starts from the colour its dialog shows: its custom colour, else its label's.
    let seed = parent
        .and_then(|id| host.with(|h| h.get_by_id::<craft::timeline::ui::MarkerDialog>(id).map(|d| (d.draft_value().custom, d.draft_value().color))))
        .and_then(|(custom, color)| custom.or_else(|| super::labels::label_of(color).map(|label| app.session.prefs.labels.rgb(label))))
        .unwrap_or([128, 128, 128]);
    let dialog = AddCustomColorDialog {
        project: app.session.project_instance.clone(),
        target: for_,
        color: color_picker::ColorDraft::new(seed).color,
        layout: app.color_panel.layout(),
        event: None,
        held: HeldAnswer::new(),
        panel_asked: false,
        panel_error: None,
    };
    let key = dialog.key();
    host.with(|host| match parent {
        Some(id) => host.open_child(dialog, id),
        None => host.open(dialog),
    });
    Ok(json!({"dialog": key}))
}

/// Every frame: take the dialog's answer.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let host = super::dialogs::host(ctx);
    let stale = host.with(|h| h.get::<AddCustomColorDialog>().filter(|d| !Arc::ptr_eq(&d.project, &app.session.project_instance)).map(StackDialog::id));
    if let Some(id) = stale {
        host.with(|h| h.cancel_by_id(ctx, id));
        return;
    }
    let answer = host.with(|h| {
        h.get_mut::<AddCustomColorDialog>().and_then(|d| {
            d.held.take().map(|c| {
                (
                    c,
                    match &d.target {
                        ColorFor::Label(params) => ColorFor::Label(params.clone()),
                        ColorFor::Marker(id) => ColorFor::Marker(*id),
                    },
                )
            })
        })
    });
    let Some((color, target)) = answer else { return };
    let result = match target {
        ColorFor::Label(mut params) => {
            params["label"] = json!(color);
            params["saveColor"] = json!(true);
            app.session.execute("edit.label", params).map(|_| ())
        }
        ColorFor::Marker(id) => app.session.execute("colors.addCustom", json!({"color": color})).map(|_| {
            host.with(|h| {
                if let Some(marker) = h.get_mut_by_id::<craft::timeline::ui::MarkerDialog>(id) {
                    marker.choose_custom(color.0);
                }
            });
        }),
    }
    .map_err(|e| craft::ui::runtime::env::Label::from(e.to_string()));
    host.with(|h| {
        if let Some(dialog) = h.get_mut::<AddCustomColorDialog>() {
            dialog.held.answer(result);
        }
    });
}

/// Returns the saved name for a colour, or its hex value when it has no name.
pub fn name(app: &FilmcraftApp, color: HexColor) -> String {
    app.session.project.custom_color_names.get(&color).filter(|s| !s.is_empty()).cloned().unwrap_or_else(|| color.hex())
}
