//! The header bar (Premiere 26 layout): Home and Import / Edit / Export on the left, the document
//! title centred, the workspace name and quick actions on the right. The menus follow the mode
//! tabs; on macOS the native menu bar carries them as well.

use craft::theme_store::Scope;
use std::cell::RefCell;

use craft::behavior::{DisplayOrder, IconId, ItemSource, SelectionChange};
use craft::menu::MenuBarUi;
use craft::theme::variant::Tone;
use craft::theme::{CustomVariant, Emphasis, RadiusStep, Tokens, VariantLook};
use craft::ui::buttons::button::ButtonStyleKey;
use craft::ui::buttons::{Button, IconButton};
use craft::ui::contract::{BodyCx, CollectionEvent, PopupKind, Props as _, Show as _, ShowCollection as _, ShowContainer as _, Sizing, clicked};
use craft::ui::patterns::dock::{SwitcherActions, SwitcherKind, WorkspaceSwitcher};
use craft::ui::runtime::commands::CommandRef;
use craft::ui::runtime::env::with_env;
use craft::ui::shell::{Title, TitleBar, TitleCentre};
use craft::ui::style::{GlyphRole, TypeRole, Variant};
use craft::ui::tabs::{Tab, TabKind, TabStrip, TextTabLook};

use crate::FilmcraftApp;
use crate::state::Mode;

/// The modes in tab order; a tab's key is its index here. Home is the house before them.
const MODES: [Mode; 3] = [Mode::Import, Mode::Edit, Mode::Export];

/// The mode tabs' source: every mode, in order, keyed by its place in [`MODES`]. With no project open the tabs show,
/// disabled: each page is an open project's.
struct ModeTabs {
    project_open: bool,
}

impl DisplayOrder<usize> for ModeTabs {
    fn len(&self) -> usize {
        MODES.len()
    }

    fn key(&self, at: usize) -> usize {
        at
    }

    fn enabled(&self, _: usize) -> bool {
        self.project_open
    }
}

impl ItemSource<usize> for ModeTabs {}

/// The workspace commands of the switcher's list, after the workspaces themselves. The ids are the
/// automation keys' tails as well (`header.workspaces.<action>`).
const WORKSPACE_ACTIONS: [&str; 4] = ["reset", "saveChanges", "saveAs", "edit"];

/// The mode a tab names, as its automation key's tail.
fn mode_key(mode: Mode) -> &'static str {
    match mode {
        Mode::Home => "home",
        Mode::Import => "import",
        Mode::Edit => "edit",
        Mode::Export => "export",
    }
}

/// Production's Discord button: the solid accent face as a full pill, apart from the app's squarer buttons.
const DISCORD_PILL: CustomVariant = CustomVariant::new::<ButtonStyleKey>("filmcraft.discord-pill", discord_pill);

fn discord_pill(tokens: &Tokens) -> VariantLook {
    VariantLook::of(Emphasis::Solid, Tone::Accent, tokens).radius(RadiusStep::Full)
}

/// A press on a mode tab gives the keyboard back when it ends, on the tab or elsewhere: on the tab, Space would pick the
/// page that shows already and play nothing. A tab the keyboard went to keeps it. `strip` is where the tabs are.
fn leave_keys_after_press(ctx: &egui::Context, strip: egui::Rect) {
    let pressed_here = egui::Id::unique("filmcraft.header.mode-pressed");
    let (pressed, released) = ctx.input(|i| {
        let at_strip = i.pointer.interact_pos().is_some_and(|at| strip.contains(at));
        (i.pointer.any_pressed() && at_strip, i.pointer.any_released())
    });
    if pressed {
        ctx.data_mut(|data| data.insert_temp(pressed_here, true));
    }
    if !released || ctx.data_mut(|data| data.remove_temp::<bool>(pressed_here)).is_none() {
        return;
    }
    let held = ctx.memory(|memory| memory.focused()).filter(|id| ctx.read_response(*id).is_some_and(|held| strip.contains(held.rect.center())));
    if let Some(id) = held {
        ctx.memory_mut(|memory| memory.surrender_focus(id));
    }
}

/// Draws the header in the title slot: Home, the mode tabs and the menus at the start, the
/// document title in the gap, then Discord, the workspace switcher with its commands (Reset to
/// Saved Layout, Save Changes to this Workspace, Save as New Workspace…, Edit Workspaces…) and the
/// quick actions at the end. A move band and the window's caption buttons are the title bar's.
///
/// With no project open (the launch screen) the bar keeps every control, Progress only while a job runs: Discord,
/// switching workspaces (their Reset, Save and Edit commands act on a project's layout), Appearance Mode and Full
/// screen work, and the mode tabs, Quick Export, Search and Volume, which act on a project, show disabled with a
/// tooltip that says to open or create one. On Home no mode tab is the shown one.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, _cx: &mut BodyCx<'_>) {
    let title = Title::new(app.document_title());
    let project_open = app.project_open();
    let home = app.ui.mode == Mode::Home;
    let show_menu_bar = app.ui.show_menu_bar;
    // The start and the end of the bar run one after the other inside one bar pass, never nested,
    // and both edit the app.
    let app = RefCell::new(app);
    // The project title shows under a native window frame too, as production's header always
    // showed it.
    // Production centred the title in the room between the menus and the end controls, not on the window.
    // Its popups (the workspace list, Quick Export) open under the bar, as production's hung from the bar's bottom edge.
    let bar = TitleBar::new().title_when_native().title_centre(TitleCentre::Gap).popups_below().show_titled(
        ui,
        title,
        |ui, _| {
            let mut guard = app.borrow_mut();
            let app: &mut FilmcraftApp = &mut guard;
            // Home at the header's icon size, as the quick actions at the end (production's 14-point house), on while
            // its page shows.
            let house = IconButton::new(IconId::new("home"))
                .label(tl!("Home").to_string())
                .tooltip(tl!("Home").to_string())
                .selected(home)
                .glyphs(GlyphRole::Header)
                .automation_key("header.home")
                .show(ui);
            if clicked(&house) {
                app.ui.mode = Mode::Home;
            }
            let current = MODES.iter().position(|mode| *mode == app.ui.mode);
            // The mode tabs are as wide as their titles, so the menus follow them and the title
            // keeps the rest of the bar. They stand apart as large tabs, in the large regular type,
            // above the menus beside them.
            let mut strip = TabStrip::new(tl!("Mode").to_string()).kind(TabKind::Text).large().sizing(Sizing::Content);
            // On Home no tab is the shown one.
            if let Some(current) = current {
                strip = strip.shown(current);
            }
            // The other modes' labels a step dimmer than the shown one's, lit under the pointer, as production's.
            let tabs = with_env(
                ui,
                |overrides| {
                    overrides.values.set(TextTabLook::Faint);
                },
                |ui| {
                    strip.show_items(ui, &ModeTabs { project_open }, &mut |at, _| {
                        let mode = MODES[*at];
                        let label = match mode {
                            Mode::Home => tl!("Home"),
                            Mode::Import => tl!("Import"),
                            Mode::Edit => tl!("Edit"),
                            Mode::Export => tl!("Export"),
                        };
                        let tab = Tab::new(label.to_string()).text_role(TypeRole::BodyLarge).automation_key(format!("header.mode.{}", mode_key(mode)));
                        if project_open { tab } else { tab.enabled(false).tooltip(needs_project(label)) }
                    })
                },
            );
            for event in tabs.response.events {
                if let CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } = event
                    && project_open
                    && let Some(at) = keys.into_iter().last()
                {
                    // `set_mode` stops the transports before Export, which only previews
                    app.set_mode(MODES[at.min(MODES.len() - 1)]);
                }
            }
            leave_keys_after_press(ui.ctx(), tabs.response.response.rect);
            if show_menu_bar {
                MenuBarUi::new(&app.menu_bar).show(ui);
            }
        },
        |ui, _| {
            let mut guard = app.borrow_mut();
            let app: &mut FilmcraftApp = &mut guard;
            let ctx = ui.ctx().clone();
            // Community: a labelled Discord button, always one click away (Home's footer has it too).
            let discord = Button::new("Discord")
                .icon(IconId::new("chat"))
                .variant(Variant::Custom(DISCORD_PILL))
                .tooltip(tl!("Join the ArtCraft Discord (discord.gg/artcraft)").to_string())
                .automation_key("header.discord")
                .show(ui);
            if clicked(&discord) {
                crate::links::open(app, &ctx, crate::links::DISCORD);
            }
            let rows: Vec<CommandRef> = WORKSPACE_ACTIONS.iter().map(|action| CommandRef::new(format!("window.workspace.{action}"))).collect();
            // The workspace lays out the editor's panels; picked on Home, it is the layout the editor opens in.
            let switched = WorkspaceSwitcher::new(&app.workspaces)
                // The name with the workspaces glyph after it, one face that opens the list.
                .kind(SwitcherKind::CapsMark)
                // The header's list shows Reset, Save Changes, Save as New and Edit under the names.
                .actions(SwitcherActions::Inline)
                .commands(rows)
                .automation_keys("header.workspaceName", "header.workspaces")
                .show(ui)
                .switched;
            if let Some(name) = switched {
                app.set_workspace(&name);
            }
            // Appearance Mode: click for the next one (Auto, Light, Dark); the icon shows the current one.
            // The mode the theme selection shows, which a theme picked from any surface sets, not the saved preference.
            let (icon, mode) = match app.theme.shown(&Scope::Suite).mode {
                Some(craft::theme::ModeChoice::System) => ("monitor", tl!("Sync with system")),
                Some(craft::theme::ModeChoice::Light) => ("sun", tl!("Light")),
                _ => ("moon", tl!("Dark")),
            };
            let tip = format!("{}: {mode}", tl!("Appearance Mode"));
            let appearance =
                IconButton::new(IconId::new(icon)).label(tip.clone()).tooltip(tip).glyphs(GlyphRole::Header).automation_key("header.appearance").show(ui);
            let _ =
                craft::ui::menu::Menu::context(tl!("Appearance Mode"), &appearance).show(ui, |ui, _| crate::panels::settings::appearance_context_menu(app, ui));
            if clicked(&appearance) {
                crate::panels::settings::cycle_appearance(app, &ctx);
            }
            quick_actions(app, ui, project_open);
            let full = IconButton::new(IconId::new("maximize_2"))
                .label(tl!("Full screen").to_string())
                .tooltip(tl!("Full screen").to_string())
                .glyphs(GlyphRole::Header)
                .automation_key("header.fullscreen")
                .show(ui);
            if clicked(&full) {
                let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
            }
        },
    );
    // The bar only reports its Close button. The close goes the way of File ▸ Exit, so unsaved changes ask first (#5683).
    if bar.close_requested {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

/// The tooltip of a control that acts on a project while none is open.
fn needs_project(name: &str) -> String {
    tlf!("{name}: open or create a project first", name = name)
}

/// The quick actions: Quick Export, Progress, Search and Volume. With no project open, Quick Export, Search and Volume
/// show disabled and say why, and Progress shows only while a job runs.
fn quick_actions(app: &mut FilmcraftApp, ui: &mut egui::Ui, project_open: bool) {
    let tip = |name: &str| if project_open { name.to_string() } else { needs_project(name) };
    // The button shows the on look while its popover is open.
    let quick_open = app.ui.export.quick_open && project_open;
    let quick = IconButton::new(IconId::new("export"))
        .label(tl!("Quick Export").to_string())
        .tooltip(tip(tl!("Quick Export")))
        .enabled(project_open)
        .popup(PopupKind::Dialog)
        .expanded(quick_open)
        .selected(quick_open)
        .glyphs(GlyphRole::Header)
        .automation_key("header.quickExport")
        .show(ui);
    if project_open {
        crate::panels::export_mode::quick_export(app, ui, &quick);
    }
    if project_open || app.background_job_running() {
        progress_button(app, ui);
    }
    let search = IconButton::new(IconId::new("search"))
        .label(tl!("Search").to_string())
        .tooltip(tip(tl!("Search")))
        .enabled(project_open)
        .glyphs(GlyphRole::Header)
        .automation_key("header.search")
        .show(ui);
    if project_open && clicked(&search) {
        // The Effects panel is the editor's: from Home or another page, the editor shows it.
        app.set_mode(Mode::Edit);
        app.show_panel(crate::dock::PanelKind::Effects);
    }
    let volume = IconButton::new(IconId::new("volume"))
        .label(tl!("Volume").to_string())
        .tooltip(tip(tl!("Volume")))
        .enabled(project_open)
        .glyphs(GlyphRole::Header)
        .automation_key("header.volume")
        .show(ui);
    if project_open && clicked(&volume) {
        app.ui.status = tl!("Master volume: use the Audio Track Mixer").into();
    }
}

/// Progress: the Export page, where the queue's jobs show.
fn progress_button(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let progress = IconButton::new(IconId::new("bell"))
        .label(tl!("Progress").to_string())
        .tooltip(tl!("Progress").to_string())
        .glyphs(GlyphRole::Header)
        .automation_key("header.notifications")
        .show(ui);
    if clicked(&progress) {
        app.set_mode(Mode::Export);
    }
}
