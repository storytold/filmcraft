//! Opaque sRGB colour editing for the colour dialogs and form colour requests, and the one app-side driver that
//! lends the app-held system colour panel to the hosted colour editors.

use std::any::Any;
use std::{cell::RefCell, rc::Rc};

use craft::color_ui::ui::{ColorPicker, ColorPickerLayout, ColorPickerOutput, PanelSession, PickedColor, SystemPanel};
use craft::theme::{Rgba, Srgba};
use craft::ui::contract::Bind;
use craft::ui::runtime::windows::WindowHost;
use filmcraft_project::HexColor;

use crate::FilmcraftApp;

/// The source of the app's system colour panel.
#[derive(Clone, Default)]
pub enum ColorPanelSource {
    /// The platform's colour panel.
    #[default]
    System,
    /// A panel the harness scripts.
    Scripted(Rc<RefCell<dyn FnMut([u8; 3]) -> Result<Box<dyn PanelSession>, String>>>),
    /// No system panel.
    Off,
}

impl ColorPanelSource {
    /// A slot whose sessions open from this source; `None` for `Off`.
    fn slot(&self) -> Option<SystemPanel> {
        match self {
            ColorPanelSource::System => Some(SystemPanel::new()),
            ColorPanelSource::Scripted(open) => {
                let open = Rc::clone(open);
                Some(SystemPanel::with(move |color| (open.borrow_mut())(color)))
            }
            ColorPanelSource::Off => None,
        }
    }

    /// The picker layout for this source: Choose Color shows only when a panel can open. Where the platform has no
    /// system panel, the editor shows inline, as production's did off macOS.
    pub fn layout(&self) -> ColorPickerLayout {
        match self {
            ColorPanelSource::System if craft::window::color_panel::available() => ColorPickerLayout::SystemPanel,
            ColorPanelSource::System | ColorPanelSource::Off => ColorPickerLayout::Compact,
            ColorPanelSource::Scripted(_) => ColorPickerLayout::SystemPanel,
        }
    }
}

/// A colour value being edited before confirmation.
#[derive(Clone, Debug)]
pub struct ColorDraft {
    /// The current colour.
    pub color: PickedColor,
}

impl ColorDraft {
    /// A draft of opaque sRGB bytes.
    pub fn new(rgb: [u8; 3]) -> Self {
        Self { color: picked(rgb) }
    }

    /// The current opaque sRGB colour.
    pub fn value(&self) -> HexColor {
        HexColor(bytes(self.color))
    }
}

fn picked([r, g, b]: [u8; 3]) -> PickedColor {
    PickedColor::rgb(Srgba::from(Rgba::rgb(r, g, b)))
}

fn bytes(color: PickedColor) -> [u8; 3] {
    let [r, g, b, _] = color.color.to_rgba().0;
    [r, g, b]
}

#[cfg(target_os = "macos")]
enum DialogSamplerEntry {
    Pending(filmcraft_platform::screen_sampler::ScreenSampler),
    /// Keeps a picked colour readable across every draw pass of the same frame so measuring or
    /// duplicate layout draws cannot consume and discard the result before the real pass runs.
    Picked { frame: u64, rgb: [u8; 3] },
}

#[cfg(target_os = "macos")]
thread_local! {
    static DIALOG_SAMPLERS: RefCell<std::collections::HashMap<String, DialogSamplerEntry>> =
        RefCell::new(std::collections::HashMap::new());
}

/// Reusable native full-screen eyedropper button (macOS `NSColorSampler`) keyed by `automation_key`.
/// Returns `Some([r, g, b])` on the frame a colour is picked.
pub(crate) fn screen_eyedropper_button(ui: &mut egui::Ui, automation_key: &str, icon_only: bool) -> Option<[u8; 3]> {
    use craft::ui::contract::{Props as _, Show as _};
    let mut picked_rgb = None;
    let mut sampling = false;
    #[cfg(target_os = "macos")]
    {
        let sizing = ui.is_sizing_pass();
        let frame = ui.ctx().cumulative_frame_nr();
        DIALOG_SAMPLERS.with(|map| {
            let mut map = map.borrow_mut();
            if sizing {
                sampling = matches!(map.get(automation_key), Some(DialogSamplerEntry::Pending(_)));
                return;
            }
            let next_state = match map.get(automation_key) {
                Some(DialogSamplerEntry::Pending(sampler)) => match sampler.poll() {
                    Some(Some(rgb)) => {
                        picked_rgb = Some(rgb);
                        ui.ctx().request_repaint();
                        Some(Some(DialogSamplerEntry::Picked { frame, rgb }))
                    }
                    Some(None) => {
                        ui.ctx().request_repaint();
                        Some(None)
                    }
                    None => {
                        sampling = true;
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
                        None
                    }
                },
                Some(DialogSamplerEntry::Picked { frame: picked_frame, rgb }) => {
                    if *picked_frame == frame {
                        picked_rgb = Some(*rgb);
                        None
                    } else {
                        Some(None)
                    }
                }
                None => None,
            };
            match next_state {
                Some(Some(entry)) => {
                    map.insert(automation_key.to_owned(), entry);
                }
                Some(None) => {
                    map.remove(automation_key);
                }
                None => {}
            }
        });
    }
    let mut btn = craft::ui::buttons::ToggleButton::new(tl!("Eyedropper (pick a color from anywhere on screen)"), Bind::given(sampling))
        .icon(craft::ui::primitives::IconSpec::svg(craft::behavior::IconId::new("eyedropper")))
        .automation_key(automation_key.to_owned());
    if icon_only {
        btn = btn.icon_only();
    }
    if let Some(on) = btn.show(ui).value().copied() {
        #[cfg(target_os = "macos")]
        if !ui.is_sizing_pass() {
            DIALOG_SAMPLERS.with(|map| {
                let mut map = map.borrow_mut();
                if on {
                    if let Some(sampler) = filmcraft_platform::screen_sampler::start() {
                        map.insert(automation_key.to_owned(), DialogSamplerEntry::Pending(sampler));
                    }
                } else {
                    map.remove(automation_key);
                }
            });
        }
        #[cfg(not(target_os = "macos"))]
        let _ = on;
    }
    picked_rgb
}

/// Shows the editor over `value`, which takes its edits, in `layout` (`ColorPanelSource::layout` of the app's source,
/// so no Choose Color button shows when no panel is offered). `panel` lends a system panel slot to the picker; a
/// hosted dialog passes `None`: the app holds the panel, offered where the layout is `SystemPanel`, and the dialog
/// keeps the output's Choose press and edits as its next `ColorEditorEvent`, and the panel reaches it through
/// `poll_hosted`. Incomplete hex digits stay in the hex field and the colour stays the last valid one, as production's
/// editor kept them, so a Choose press with half-typed digits opens the panel on that colour.
pub fn show(ui: &mut egui::Ui, prefix: &str, value: &mut PickedColor, panel: Option<&mut SystemPanel>, layout: ColorPickerLayout) -> ColorPickerOutput {
    let picker = ColorPicker::new(tl!("Color"), Bind::bound(value))
        .layout(layout)
        .automation_key(prefix)
        .keeps_incomplete_hex(true)
        // Production's colour editors opened with nothing focused.
        .hex_unfocused(true)
        // Production said what the hex field wants under it while its digits were no colour, in its own words. The
        // picker's own note line, not a words override around it: an override applied inside a dialog body would be
        // re-derived in each of the body's measuring runs.
        .incomplete_hex_note(tl!("Enter six hex digits, for example FF80C0."));
    let out = match panel {
        Some(panel) => picker.system_panel(panel).show(ui),
        None => picker.hosted_panel(layout == ColorPickerLayout::SystemPanel).show(ui),
    };
    if let Some(rgb) = screen_eyedropper_button(ui, &format!("{prefix}.eyedropper"), false) {
        *value = picked(rgb);
    }
    out
}

/// What a hosted colour editor reports to [`poll_hosted`] in one pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ColorEditorEvent {
    /// The user edited the colour; the payload is the colour after the edits. An open panel is set to it.
    Values(PickedColor),
    /// The user pressed Choose Color; the payload is the editor's colour, which the panel opens with.
    Choose(PickedColor),
    /// The editor stopped editing a colour while its dialog stays open (the palette manager back at its list); an
    /// open panel closes.
    Done,
}

impl ColorEditorEvent {
    /// The event of a pass of [`show`]: its Choose press, else its edits, with `value`, the colour after them.
    pub(crate) fn of(output: &ColorPickerOutput, value: PickedColor) -> Option<ColorEditorEvent> {
        if output.choose {
            Some(ColorEditorEvent::Choose(value))
        } else if !output.events.is_empty() {
            Some(ColorEditorEvent::Values(value))
        } else {
            None
        }
    }
}

/// A hosted dialog that edits a colour with [`show`] and `panel: None`.
///
/// [`poll_hosted`] calls `poll` once per pass on the top dialog when it is one of these, after the dialog's own pass.
/// `poll` returns the event the dialog kept from that pass, if any; with none, it applies
/// [`take_panel_color`] to its colour when that differs (a colour the user chose in the panel), so the user's own
/// edit of a pass always wins over the panel's reading. `poll` runs inside the dialog host's lock: it reaches the app
/// through `app`, never through the dialog host.
pub(crate) trait HostedColorEditor {
    fn poll(&mut self, app: &mut FilmcraftApp, ui: &mut egui::Ui) -> Option<ColorEditorEvent>;

    /// The system panel could not open or stopped answering with `error`: an editor that can falls back to its
    /// inline picker and says why, as production's did.
    fn panel_failed(&mut self, _error: &str) {}
}

/// The colour the app-held panel reported this pass for the editor [`poll_hosted`] is polling.
pub(crate) fn take_panel_color(app: &mut FilmcraftApp) -> Option<PickedColor> {
    app.hosted_color_panel.color.take()
}

/// The hosted editor that owns the app-held panel.
#[derive(Default)]
pub(crate) struct HostedPanel {
    /// The dialog whose Choose press opened the panel.
    owner: Option<egui::Id>,
    /// The panel's reading of this pass, until the owner's `poll` takes it.
    color: Option<PickedColor>,
}

fn hosted_editor(dialog: &mut dyn Any) -> Option<&mut dyn HostedColorEditor> {
    use crate::panels::{command_forms::ColorEditor, custom_colors::AddCustomColorDialog, palette_manager::PaletteManagerDialog};

    if dialog.is::<ColorEditor>() {
        return dialog.downcast_mut::<ColorEditor>().map(|editor| editor as &mut dyn HostedColorEditor);
    }
    if dialog.is::<AddCustomColorDialog>() {
        return dialog.downcast_mut::<AddCustomColorDialog>().map(|editor| editor as &mut dyn HostedColorEditor);
    }
    dialog.downcast_mut::<PaletteManagerDialog>().map(|editor| editor as &mut dyn HostedColorEditor)
}

fn close_panel(app: &mut FilmcraftApp) {
    if let Some(panel) = app.color_panel_slot.as_mut() {
        panel.close();
    }
    app.hosted_color_panel.owner = None;
}

/// Syncs the top hosted colour editor and the app-held panel, once per pass: the editor's Choose press opens the
/// panel from `app.color_panel`, its edits set the open panel, the panel's colour goes back to it, and the panel
/// closes when its editor is no longer the top dialog. A failure shows in the status bar.
pub(crate) fn poll_hosted(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let dialogs = crate::panels::dialogs::host(ui.ctx());
    let failed = dialogs.with(|host| {
        let top = host.stack().top();
        let editor = top.and_then(|id| Some((id, hosted_editor(host.get_dyn_mut(id)?)?)));
        sync(app, ui, editor)
    });
    if let Err(error) = failed {
        app.ui.status = tlf!("System color picker unavailable: {error}", error);
    }
}

fn sync(app: &mut FilmcraftApp, ui: &mut egui::Ui, editor: Option<(egui::Id, &mut dyn HostedColorEditor)>) -> Result<(), String> {
    let Some((id, editor)) = editor else {
        close_panel(app);
        return Ok(());
    };
    if app.hosted_color_panel.owner.is_some_and(|owner| owner != id) {
        close_panel(app);
    }
    if matches!(app.color_panel, ColorPanelSource::Off) {
        app.color_panel_slot = None;
        app.hosted_color_panel.owner = None;
    }
    let mut failed = Ok(());
    if app.hosted_color_panel.owner == Some(id)
        && let Some(reading) = app.color_panel_slot.as_ref().and_then(|panel| panel.poll(ui.ctx()))
    {
        match reading {
            Ok(state) => {
                app.hosted_color_panel.color = state.color.map(picked);
                // A panel hidden while the app is inactive keeps its session; Choose Color brings it back.
                if !state.open && (state.color.is_none() || WindowHost::of(ui.ctx()).shell().window.active) {
                    close_panel(app);
                }
            }
            Err(error) => {
                close_panel(app);
                editor.panel_failed(&error);
                failed = Err(error);
            }
        }
    }
    let event = editor.poll(app, ui);
    app.hosted_color_panel.color = None;
    match event {
        Some(ColorEditorEvent::Choose(color)) => {
            // The source can change between openings (`ui.set colorPanel`), so each opening takes a fresh slot.
            close_panel(app);
            app.color_panel_slot = app.color_panel.slot();
            if let Some(panel) = app.color_panel_slot.as_mut() {
                if let Err(error) = panel.open(bytes(color)) {
                    editor.panel_failed(&error);
                    return Err(error);
                }
                app.hosted_color_panel.owner = Some(id);
            }
        }
        Some(ColorEditorEvent::Values(color)) => {
            if app.hosted_color_panel.owner == Some(id)
                && let Some(panel) = app.color_panel_slot.as_ref()
                && let Err(error) = panel.set(bytes(color))
            {
                close_panel(app);
                editor.panel_failed(&error);
                failed = Err(error);
            }
        }
        Some(ColorEditorEvent::Done) => close_panel(app),
        None => {}
    }
    failed
}
