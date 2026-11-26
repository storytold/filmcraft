//! The menu bar model: the nine menus built from the app's state, and the per-pass sync of the
//! menu bar the framework draws and the native menu (sh.A3).

use craft::menu::{
    Gate, ItemRole, ItemState, LanguageChoice, LanguageLabels, LanguageMenu, LayoutOptions, MenuBar, MenuRole, Node, Row, ThemeChoice, ThemeLabels, ThemeMenu,
    ThemeRow, apply_keymap, apply_state, from_items, mac_layout,
};

use craft::ui::contract::Tracked;

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::menus::{self, UI_COMMANDS};

/// The nine menus, left to right.
pub const MENUS: [&str; 9] = ["File", "Edit", "Clip", "Sequence", "Markers", "Graphics and Titles", "View", "Window", "Help"];

/// One item of the bar as `ui.menu.list` and `examples/menu_tree.rs` list it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct MenuEntry {
    pub id: String,
    pub label: String,
    pub path: Vec<String>,
    pub shortcut: Option<String>,
    pub enabled: bool,
    /// Check state of toggle and radio items; absent for plain items.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
}

/// Every item of the bar in menu order, with the path of menu titles that leads to it.
pub fn list(bar: &MenuBar) -> Vec<MenuEntry> {
    fn walk(nodes: &[Node], path: &mut Vec<String>, out: &mut Vec<MenuEntry>) {
        for node in nodes {
            match node {
                Node::Item(it) => out.push(MenuEntry {
                    id: it.command.id.clone(),
                    label: it.label.clone(),
                    path: path.clone(),
                    shortcut: it.shortcut.map(|c| c.portable()),
                    enabled: it.enabled,
                    checked: it.kind.checked(),
                }),
                Node::Submenu { label, children, .. } => {
                    path.push(label.clone());
                    walk(children, path, out);
                    path.pop();
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    for menu in &bar.menus {
        walk(&menu.children, &mut vec![menu.title.clone()], &mut out);
    }
    out
}

/// The menu bar of a default app, as the shipped menu: English, default preferences.
pub fn shipped() -> Vec<MenuEntry> {
    let app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
    list(&build(&app))
}

fn translate(text: &str) -> String {
    crate::i18n::I18N.t(crate::i18n::lang(), text).to_string()
}

/// The rows of every menu but the language and appearance submenus.
fn rows(app: &FilmcraftApp) -> Vec<Row> {
    use filmcraft_project::Label;
    let prefs = &app.session.prefs;
    let hint = |row: Row| match crate::links::menu_hint(&row.command.id) {
        Some(text) => row.tooltip(text),
        None => row,
    };
    // The framework builds the language and appearance submenus itself, and the workspace rows come from the
    // workspace set below; only the layout commands of Workspaces are table rows.
    let own = |menu: &[&str], id: &str| match menu {
        ["Edit", "Language", ..] | ["View", "Appearance", ..] => true,
        ["Window", "Workspaces", ..] => !id.strip_prefix("window.workspace.").is_some_and(|k| ["reset", "saveChanges", "saveAs", "edit"].contains(&k)),
        _ => false,
    };
    let mut rows: Vec<Row> = Vec::new();
    for c in filmcraft_engine::command_specs() {
        if c.menu.is_empty() {
            continue;
        }
        let row = match c.id.strip_prefix("edit.label.").and_then(Label::from_name) {
            // Edit ▸ Label items carry the names and colours from Settings ▸ Labels
            Some(l) => {
                let name = prefs.labels.name(l);
                Row::new(c.menu, c.id, translate(&name)).english(name.clone()).swatch(crate::panels::labels::rgba(&prefs.labels, l, None))
            }
            None => Row::new(c.menu, c.id, translate(c.label)).english(c.label),
        };
        rows.push(hint(row));
    }
    for c in UI_COMMANDS.iter().chain(crate::panels::keyboard::COMMANDS) {
        if c.menu.is_empty() || own(c.menu, c.id) {
            continue;
        }
        rows.push(hint(Row::new(c.menu, c.id, translate(c.label)).english(c.label)));
    }
    // File ▸ Open Recent after Open Project…: the recent projects, newest first, then Clear
    // Recent Files, which is always there so the submenu exists before the first save.
    if let Some(at) = rows.iter().position(|r| r.command.id == "file.open") {
        let path = ["File", "Open Recent"];
        let recent = &prefs.general.recent_projects;
        let mut sub: Vec<Row> =
            recent.iter().enumerate().map(|(i, p)| Row::new(&path, format!("file.openRecent.{i}").as_str(), menus::recent_name(p))).collect();
        sub.push(Row::new(&path, "file.clearRecent", translate("Clear Recent Files")).english("Clear Recent Files"));
        rows.splice(at + 1..at + 1, sub);
    }
    // `WindowMenuRows` draws check rows into a `Ui` rather than giving model rows, so the bar's panel rows are
    // plain commands whose check state is the command's (`command_states`).
    for p in PanelKind::ALL {
        rows.push(Row::new(&["Window"], menus::panel_command_id(p).as_str(), translate(p.title())).english(p.title()));
    }
    // Window ▸ Workspaces: every workspace, then the layout commands the command table gave.
    let workspaces = crate::panels::workspaces::workspace_rows(app);
    let actions = rows.iter().position(|r| r.path == ["Window", "Workspaces"]).unwrap_or(rows.len());
    rows.splice(actions..actions, workspaces);
    rows
}

/// The Appearance choice the theme client shows: the system mode, or the theme of the shown mode's slot.
fn current_theme(app: &FilmcraftApp) -> ThemeChoice {
    // PLAN: assumed `craft::theme::ModeChoice` is reachable at this path (theme `selection.rs:15`)
    use craft::theme::ModeChoice;
    let shown = app.theme.shown();
    let dark = match shown.mode {
        Some(ModeChoice::Dark) => true,
        Some(ModeChoice::Light) => false,
        _ => return ThemeChoice::System,
    };
    let slot = if dark { shown.theme_dark } else { shown.theme_light };
    slot.map_or(ThemeChoice::System, |id| ThemeChoice::theme(id, dark))
}

/// The menu bar of the app's current state.
pub fn build(app: &FilmcraftApp) -> MenuBar {
    let mut bar = from_items(&MENUS, &rows(app));
    for (title, role) in [("File", MenuRole::File), ("Edit", MenuRole::Edit), ("View", MenuRole::View), ("Window", MenuRole::Window), ("Help", MenuRole::Help)]
    {
        bar.tag_menu(title, role);
    }
    bar.tag_item(&craft::menu::CommandRef::new("app.about"), ItemRole::About);
    bar.tag_item(&craft::menu::CommandRef::new("app.quit"), ItemRole::Quit);
    bar.tag_submenu(MenuRole::Edit, "Preferences", ItemRole::Settings);

    let choice = match app.session.prefs.general.interface_language.as_str() {
        "system" => LanguageChoice::Automatic,
        code => LanguageChoice::Code(code.to_string()),
    };
    let language = LanguageMenu::from_i18n(&crate::i18n::I18N, choice).submenu(&LanguageLabels::default());
    let appearance = ThemeMenu::new(theme_rows(), current_theme(app)).submenu(&ThemeLabels::default());
    if let Some(view) = bar.menus.iter_mut().find(|m| m.role == MenuRole::View) {
        view.children.push(language);
        view.children.push(appearance);
    }
    bar
}

/// The themes of Settings ▸ Appearance ▸ Color Theme as Appearance rows, from the one table of saved names.
fn theme_rows() -> Vec<ThemeRow> {
    // PLAN: assumed `appearance::COLOR_THEMES: [(command suffix, saved name, English label); 3]` (shell-w16)
    crate::appearance::COLOR_THEMES
        .iter()
        .map(|(_, saved, name)| {
            let (id, mode) = crate::appearance::theme_for(saved);
            ThemeRow::new(id, mode == craft::theme::Mode::Dark, translate(name))
        })
        .collect()
}

/// Runs the keymap, command states and text-editing gate into the menu bar, syncs the held
/// native menu on every OS (creating one on macOS when none is held) and invokes the clicked
/// rows through `menus::invoke`.
pub(crate) fn sync(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let field = ctx.text_edit_focused();
    let editing = field || app.ui.gfx_edit.is_some();
    // The rows read the preferences, the workspaces and the theme client, which carry no revision to key on, so the
    // bar is laid out and given its keymap and states each pass, and `app.menu_bar` is written (its revision moves)
    // only when the result differs from what it holds.
    // PLAN: assumed `Tracked::new(value)` and `Shortcuts::keymap(&self) -> &Keymap` (sh.A14, shell-w13)
    let mut fresh = Tracked::new(build(app));
    apply_keymap(&mut fresh, app.session.shortcuts.keymap());
    let states: std::collections::HashMap<String, (bool, Option<bool>)> =
        fresh.items().into_iter().map(|it| (it.command.id.clone(), menus::state_of(app, &it.command.id))).collect();
    apply_state(&mut fresh, |command| {
        let (mut enabled, checked) = states.get(&command.id).copied().unwrap_or((true, None));
        // AppKit sends no disabled item's command, so the Edit items a text editor takes stay enabled
        enabled |= editing && menus::text_keeps_enabled(&command.id, field);
        let mut state = ItemState::default();
        state.enabled = enabled;
        state.checked = checked;
        state
    });
    if *fresh != *app.menu_bar {
        let built = (*fresh).clone();
        app.menu_bar.edit(|current| *current = built);
    }
    let gate = Gate::default().text_editing(editing);
    let generation = menus::catalog_generation(app);
    #[cfg(target_os = "macos")]
    if app.native_menu.is_none() {
        app.native_menu = craft::menu::mac::install(ctx, &app.menu_bar);
    }
    let mut clicks = Vec::new();
    if let Some(native) = app.native_menu.as_mut() {
        native.poll(ctx);
        native.set_gate(gate);
        let revision = app.menu_bar.revision();
        let bar = &app.menu_bar;
        let clashes = native.sync_with(&(revision.source, revision.count, generation), || {
            let label = |english: &'static str| translate(english);
            mac_layout(bar, &LayoutOptions::new("FilmCraft").label(&label))
        });
        for clash in clashes {
            log::warn!("the {} shortcut clashes with {}: {}", clash.shortcut.portable(), clash.system, clash.resolution);
        }
        clicks = native.take_clicks(ctx);
    }
    for command in clicks {
        if let Err(e) = menus::invoke(app, ctx, &command.id, command.params) {
            app.ui.status = e;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use craft::menu::{Backend, CommandRef, Dispatch, Event, NativeMenu};

    use super::*;

    fn default_app() -> FilmcraftApp {
        FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default())
    }

    /// A native backend that keeps the last bar it was synced with.
    struct Recorder(Rc<RefCell<Option<MenuBar>>>);

    impl Backend for Recorder {
        fn sync(&mut self, bar: &MenuBar) {
            *self.0.borrow_mut() = Some(bar.clone());
        }
        fn drain(&mut self) -> Vec<Event> {
            Vec::new()
        }
        fn attach(&mut self, _dispatch: Dispatch) {}
    }

    fn has(nodes: &[Node], id: &str) -> bool {
        nodes.iter().any(|n| match n {
            Node::Item(it) => it.command.id == id,
            Node::Submenu { children, .. } => has(children, id),
            _ => false,
        })
    }

    /// #1953: while a graphic's text is edited its Copy, Cut, Paste and Select All stay enabled in the
    /// native menu whatever the project allows, and Undo stays the project's.
    #[test]
    fn native_edit_items_stay_enabled_while_a_graphic_text_is_edited() {
        let ctx = egui::Context::default();
        let mut app = default_app();
        assert!(app.session.project.items.is_empty() && !app.session.is_enabled("edit.copy"), "the premise: nothing to copy");
        // PLAN: assumed `GfxEdit: Default` (gr.A15 keeps the type)
        app.ui.gfx_edit = Some(Default::default());
        let seen = Rc::new(RefCell::new(None));
        app.native_menu = Some(NativeMenu::new(Box::new(Recorder(seen.clone()))));
        sync(&mut app, &ctx);
        let bar = seen.borrow().clone().expect("the native menu was synced");
        for id in ["edit.copy", "edit.cut", "edit.paste", "edit.selectAll"] {
            assert!(bar.find(&CommandRef::new(id)).is_some_and(|it| it.enabled), "{id} is enabled");
        }
        let undo = bar.find(&CommandRef::new("edit.undo")).expect("Undo is in the bar");
        assert_eq!(undo.enabled, app.session.is_enabled("edit.undo"));
    }

    #[test]
    fn edit_label_menu_swatch_uses_current_custom_palette() {
        use filmcraft_engine::settings::label_id;
        use filmcraft_project::Label;
        let mut app = default_app();
        let id = CommandRef::new("edit.label.Iris");
        let default = build(&app).find(&id).and_then(|it| it.swatch).expect("a swatch");
        app.session.prefs.labels.colors.get_mut(&label_id(Label::Iris)).unwrap().color = "#12ab34".into();
        let custom = build(&app).find(&id).and_then(|it| it.swatch).expect("a swatch");
        assert!(custom.same_rgb8(craft::theme::color::Srgba::from_hex("#12ab34").unwrap()));
        assert!(!custom.same_rgb8(default), "the swatch follows the palette");
    }

    /// What `cargo xtask parity` measures: every item sits under a top-level menu, and Window ▸
    /// Workspaces lists the built-in workspaces before the layout commands, none checked.
    #[test]
    fn default_menu_items_are_the_shipped_menu_bar() {
        let bar = build(&default_app());
        let titles: Vec<&str> = bar.menus.iter().map(|m| m.title.as_str()).collect();
        assert_eq!(titles, MENUS);
        let entries = list(&bar);
        assert!(entries.iter().all(|e| MENUS.contains(&e.path[0].as_str())));
        let workspaces: Vec<&MenuEntry> = entries.iter().filter(|e| e.path == ["Window", "Workspaces"]).collect();
        let first_action =
            workspaces.iter().position(|e| e.id.strip_prefix("window.workspace.").is_some_and(|k| ["reset", "saveChanges", "saveAs", "edit"].contains(&k)));
        let built_in = crate::dock::builtin_set().len();
        assert!(first_action.is_some_and(|at| at >= built_in), "built-ins come before the layout rows");
        assert!(workspaces.iter().all(|e| e.checked != Some(true)), "none is checked");
        let file = bar.menu(MenuRole::File).expect("a File menu");
        assert!(has(&file.children, "file.save"));
    }

    /// A-2: the catalog's revision is the cache key of the keymap and the menu.
    #[test]
    fn the_catalog_revision_moves_with_the_shortcuts_and_the_language_only() {
        use crate::i18n::{I18N, lang, set_lang};
        let mut app = default_app();
        let generation = |app: &FilmcraftApp| menus::catalog(app).expect("the catalog builds").generation();
        let first = generation(&app);
        assert_eq!(generation(&app), first, "nothing changed");
        app.session.shortcuts.notify_changed();
        let edited = generation(&app);
        assert_ne!(edited, first, "a shortcut edit");
        let before = lang();
        set_lang(I18N.from_code("fr").expect("French is offered"));
        let french = generation(&app);
        set_lang(before);
        assert_ne!(french, edited, "a language change");
    }
}
