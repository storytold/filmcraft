//! The header bar (Premiere 26 layout): Home and Import / Edit / Export on the left, the document
//! title centred, the workspace name and quick actions on the right. The menus follow the mode
//! tabs; on macOS the native menu bar carries them as well.

use craft::theme_store::Scope;
use std::cell::RefCell;

use craft::behavior::overlay::{Align as OverlayAlign, Side};
use craft::behavior::{DisplayOrder, IconId, ItemSource, SelectionChange};
use craft::menu::MenuBarUi;
use craft::ui::buttons::{Button, IconButton};
use craft::ui::contract::overlay::{Anchor, Place};
use craft::ui::contract::{
    Bind, BodyCx, CollectionEvent, LeastWidth, PopupKind, Props as _, Show as _, ShowCollection as _, ShowContainer as _, Sizing, clicked,
};
use craft::ui::display::{Shade, Text};
use craft::ui::patterns::dock::{SwitcherActions, SwitcherKind, WorkspaceSwitcher};
use craft::ui::popover::Popover;
use craft::ui::runtime::commands::CommandRef;
use craft::ui::runtime::env::with_env;
use craft::ui::shell::{Title, TitleBar, TitleCentre};
use craft::ui::style::{GlyphRole, TypeRole};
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

/// Draws the header in the title slot: Home, the mode tabs and the menus at the start, the
/// document title in the gap, then Discord, the workspace switcher with its commands (Reset to
/// Saved Layout, Save Changes to this Workspace, Save as New Workspace…, Edit Workspaces…) and the
/// quick actions at the end. A move band and the window's caption buttons are the title bar's.
///
/// With no project open (the launch screen) the bar keeps every control, Progress only once there are jobs: Discord,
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
            if show_menu_bar {
                MenuBarUi::new(&app.menu_bar).show(ui);
            }
        },
        |ui, _| {
            let mut guard = app.borrow_mut();
            let app: &mut FilmcraftApp = &mut guard;
            let ctx = ui.ctx().clone();
            // Community: the Discord invite one click away as a quiet icon, like the header's other tools, so it does
            // not draw the eye from the work (Home's sidebar has it too).
            let discord = IconButton::new(IconId::new("chat"))
                .label(tl!("ArtCraft Discord").to_string())
                .tooltip(tl!("Join the ArtCraft Discord (discord.gg/artcraft)").to_string())
                .glyphs(GlyphRole::Header)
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
            // The tip names the mode a click moves to, so the button says what it will do.
            let shown = app.theme.shown(&Scope::Suite).mode;
            let mode_name = |mode: Option<craft::theme::ModeChoice>| match mode {
                Some(craft::theme::ModeChoice::System) => ("monitor", tl!("Sync with system")),
                Some(craft::theme::ModeChoice::Light) => ("sun", tl!("Light")),
                _ => ("moon", tl!("Dark")),
            };
            let ((icon, mode), (_, next)) = (mode_name(shown), mode_name(Some(crate::panels::settings::next_mode(shown))));
            let label = format!("{}: {mode}", tl!("Appearance Mode"));
            let tip = tlf!("{label}. Click for {next}; right-click for Appearance Settings and favorite themes", label = label, next = next);
            let appearance =
                IconButton::new(IconId::new(icon)).label(label).tooltip(tip).glyphs(GlyphRole::Header).automation_key("header.appearance").show(ui);
            let _ =
                craft::ui::menu::Menu::context(tl!("Appearance Mode"), &appearance).show(ui, |ui, _| crate::panels::settings::appearance_context_menu(app, ui));
            if clicked(&appearance) {
                crate::panels::settings::cycle_appearance(app, &ctx);
            }
            quick_actions(app, ui, project_open);
            // While the window is full screen the button shows pressed and says it leaves it.
            let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
            let full_name = if fullscreen { tl!("Exit Full Screen") } else { tl!("Full Screen") };
            let full = IconButton::new(IconId::new("maximize_2"))
                .label(full_name.to_string())
                .tooltip(full_name.to_string())
                .selected(fullscreen)
                .glyphs(GlyphRole::Header)
                .automation_key("header.fullscreen")
                .show(ui);
            if clicked(&full) {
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
    if project_open || !app.session.jobs.is_empty() {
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

/// Progress: how the background jobs (exports, previews, proxies, transcripts) stand. A dot marks it while one
/// runs, and its name says how many run and how far a lone one is; a click opens the jobs with their progress and Cancel, and
/// the Export page one click further.
fn progress_button(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let views = crate::jobs::job_views(app);
    let running: Vec<&crate::jobs::JobView> = views.iter().filter(|job| job.phase == crate::jobs::JobPhase::Running).collect();
    let label = match running.as_slice() {
        [] => tl!("Progress: no jobs running").to_string(),
        [job] => match job.fraction {
            Some(f) => tlf!("Progress: {label}, {pct} %", label = job.label, pct = format!("{:.0}", f * 100.0)),
            None => tlf!("Progress: {label}", label = job.label),
        },
        many => tlf!("Progress: {count} jobs running", count = many.len()),
    };
    let open = app.ui.panels.progress.popover_open;
    let progress = IconButton::new(IconId::new("bell"))
        .label(label.clone())
        .tooltip(label)
        .popup(PopupKind::Dialog)
        .expanded(open)
        .selected(open)
        .glyphs(GlyphRole::Header)
        .automation_key("header.notifications")
        .show(ui);
    // A running job puts an accent dot on the bell's top corner, so progress shows without opening anything.
    if !running.is_empty() {
        let env = craft::ui::runtime::env::Env::of(ui);
        let sx = craft::ui::style::StyleCx::of_env(ui.ctx(), &env);
        let rect = progress.response.rect;
        let radius = rect.height() * 0.12;
        let centre = egui::pos2(rect.right() - radius * 2.0, rect.top() + radius * 2.0);
        ui.painter().circle_filled(centre, radius, sx.color(sx.tokens.color.accent.indicator).egui());
    }
    if clicked(&progress) {
        app.ui.panels.progress.popover_open = !open;
    }
    if !app.ui.panels.progress.popover_open {
        return;
    }
    let mut to_export = false;
    let mut shown = app.ui.panels.progress.popover_open;
    let popover = Popover::new(tl!("Progress"), Bind::bound(&mut shown))
        .automation_key("progressPopover")
        .opened_by(&progress)
        .overlay(|overlay| overlay.place(Place::anchored(Anchor::Response, Side::Below, OverlayAlign::End)))
        .least_width(LeastWidth::Popover)
        .max_width(LeastWidth::Popover);
    let _ = popover.show(ui, |ui, _| {
        Text::new(tl!("Progress")).role(TypeRole::Title).show(ui);
        if views.is_empty() {
            Text::new(tl!("No jobs yet. Exports, previews and transcripts show here while they run.")).shade(Shade::Muted).show(ui);
        } else {
            crate::panels::events::job_list(app, ui, "progressPopover.jobs");
        }
        to_export = Button::new(tl!("Open Export Page")).automation_key("progressPopover.export").show(ui).clicked();
    });
    app.ui.panels.progress.popover_open = shown && !to_export;
    if to_export {
        app.set_mode(Mode::Export);
    }
}
