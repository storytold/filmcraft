//! The menu bar model: the nine menus built from the app's state, and the per-pass sync of the
//! menu bar the framework draws and the native menu.

use craft::menu::{
    Gate, Item, ItemRole, ItemState, LanguageChoice, LanguageLabels, LanguageMenu, LanguageRow, LayoutOptions, MenuBar, MenuRole, Node, Row, ThemeChoice,
    ThemeLabels, apply_keymap, apply_state, from_items, mac_layout,
};
use craft::theme_store::Scope;
use craft::ui::contract::Tracked;

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::menus::{self, UI_COMMANDS};

/// The nine menus, left to right.
pub const MENUS: [&str; 9] = ["File", "Edit", "Clip", "Sequence", "Markers", "Graphics", "View", "Window", "Help"];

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
    // English whatever language this thread's interface shows
    crate::i18n::in_english(|| {
        let mut session = filmcraft_engine::Session::default();
        session.prefs.general.interface_language = "en".into();
        let app = FilmcraftApp::new(session, &egui::Context::default());
        list(&build(&app))
    })
}

fn translate(app: &FilmcraftApp, text: &str) -> String {
    crate::i18n::display_name(text, app.session.prefs.general.show_english_labels).into_owned()
}

/// The rows of every menu but the language and appearance submenus.
fn rows(app: &FilmcraftApp) -> Vec<Row> {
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
        let row = match label_choice_of(c.id) {
            // Edit ▸ Label and Markers ▸ Add Colored Marker items carry the names and colours from Settings ▸ Labels:
            // a name the user typed is shown as typed, a name FilmCraft ships is translated
            Some(l) => {
                let name = prefs.labels.name(l);
                Row::new(c.menu, c.id, crate::panels::labels::menu_name(&prefs.labels, l, prefs.general.show_english_labels))
                    .english(name)
                    .swatch(crate::panels::labels::rgba(&prefs.labels, l, None))
            }
            // Clip ▸ Link says what Cmd+L will do, as the Timeline's clip menu does (#1103)
            None if c.id == "clip.link" && filmcraft_engine::commands::link_unlinks(&app.session, &app.session.state.selection) => {
                Row::new(c.menu, c.id, translate(app, "Unlink")).english("Unlink")
            }
            None => Row::new(c.menu, c.id, translate(app, c.label)).english(c.label),
        };
        rows.push(hint(row));
    }
    for c in UI_COMMANDS.iter().chain(crate::panels::keyboard::COMMANDS) {
        if c.menu.is_empty() || own(c.menu, c.id) {
            continue;
        }
        rows.push(hint(Row::new(c.menu, c.id, translate(app, c.label)).english(c.label)));
    }
    // File ▸ Open Recent after Open Project…: the recent projects, newest first, then Clear
    // Recent Files, which is always there so the submenu exists before the first save.
    if let Some(at) = rows.iter().position(|r| r.command.id == "file.open") {
        let path = ["File", "Open Recent"];
        let recent = &prefs.general.recent_projects;
        let mut sub: Vec<Row> =
            recent.iter().enumerate().map(|(i, p)| Row::new(&path, format!("file.openRecent.{i}").as_str(), menus::recent_name(p))).collect();
        sub.push(Row::new(&path, "file.clearRecent", translate(app, "Clear Recent Files")).english("Clear Recent Files"));
        rows.splice(at + 1..at + 1, sub);
    }
    // `WindowMenuRows` draws check rows into a `Ui` rather than giving model rows, so the bar's panel rows are
    // plain commands whose check state is the command's (`menus::state_of`: open or not).
    for p in PanelKind::ALL {
        let label = menus::panel_menu_label(p);
        rows.push(Row::new(&["Window"], menus::panel_command_id(p).as_str(), translate(app, label)).english(label));
    }
    // Window ▸ Workspaces: every workspace, then the layout commands the command table gave.
    let workspaces = crate::panels::workspaces::workspace_rows(app);
    let actions = rows.iter().position(|r| r.path == ["Window", "Workspaces"]).unwrap_or(rows.len());
    rows.splice(actions..actions, workspaces);
    rows
}

/// The label an Edit ▸ Label or Markers ▸ Add Colored Marker command stands for.
fn label_choice_of(id: &str) -> Option<filmcraft_project::Label> {
    id.strip_prefix("edit.label.").and_then(filmcraft_project::Label::from_name).or_else(|| filmcraft_engine::marker_color_commands::color_of(id))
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
    // In the order of Settings ▸ Interface Language (`i18n::LANGUAGES`), as production lists them.
    let rows = crate::i18n::LANGUAGES.iter().map(|(code, name)| LanguageRow::new(*code, *name)).collect();
    let language = LanguageMenu::new(rows, choice).submenu(&LanguageLabels::default());
    let appearance = theme_menu(app, &ThemeLabels::default());
    // Language sits in Edit before Keyboard Shortcuts, as production placed it; Appearance ends View.
    if let Some(edit) = bar.menus.iter_mut().find(|m| m.role == MenuRole::Edit) {
        let at =
            edit.children.iter().position(|node| matches!(node, Node::Item(it) if it.command.id == "app.keyboardShortcuts")).unwrap_or(edit.children.len());
        edit.children.insert(at, language);
    }
    if let Some(view) = bar.menus.iter_mut().find(|m| m.role == MenuRole::View) {
        view.children.push(appearance);
    }
    // Every command row is automation-addressable as `menu.<command id>`, production's ids.
    fn key_rows(nodes: &mut [Node]) {
        for node in nodes {
            match node {
                Node::Item(it) => {
                    if it.key.is_none() {
                        it.key = Some(format!("menu.{}", it.command.id));
                    }
                }
                Node::Submenu { children, .. } => key_rows(children),
                _ => {}
            }
        }
    }
    // The menu and submenu titles come from the rows' English paths; each shows in the interface language and keeps
    // its English name.
    fn translate_titles(app: &FilmcraftApp, nodes: &mut [Node]) {
        for node in nodes {
            if let Node::Submenu { label, english, children, .. } = node {
                if english.is_none() {
                    *english = Some(label.clone());
                    *label = translate(app, label);
                }
                translate_titles(app, children);
            }
        }
    }
    // Each title is `menu.<English title>`, as production keys them.
    for menu in &mut bar.menus {
        if menu.english.is_none() {
            menu.english = Some(menu.title.clone());
            menu.title = translate(app, &menu.title);
        }
        menu.key = Some(format!("menu.{}", menu.english.as_deref().unwrap_or(&menu.title)));
        key_rows(&mut menu.children);
        translate_titles(app, &mut menu.children);
    }
    bar
}

/// FilmCraft's flat Appearance menu uses the shared theme commands and labels.
fn theme_menu(app: &FilmcraftApp, labels: &ThemeLabels) -> Node {
    use craft::theme::{Mode, ModeChoice};
    let shown = crate::appearance::fixed_theme(&app.theme.shown(&Scope::Suite));
    let radio = |choice: ThemeChoice, label: &str, checked| Node::Item(Item::new(choice.command(), label).radio(checked));
    let mut rows = vec![radio(ThemeChoice::Mode(ModeChoice::System), labels.system.as_str(), shown.is_none())];
    for mode in [Mode::Light, Mode::Dark] {
        rows.push(Node::Separator);
        let dark = mode == Mode::Dark;
        for (_, saved, name) in crate::appearance::COLOR_THEMES {
            let theme = crate::appearance::theme_for(saved);
            if theme.1 == mode {
                let checked = shown.as_ref() == Some(&theme);
                rows.push(radio(ThemeChoice::theme(theme.0, dark), &translate(app, name), checked));
            }
        }
    }
    rows.push(Node::Separator);
    rows.push(Node::Item(Item::new(ThemeChoice::NextMode.command(), labels.toggle.as_str())));
    Node::submenu(labels.theme.as_str(), rows).role(ItemRole::Appearance)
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
            let label = |english: &'static str| crate::i18n::display_name(english, app.session.prefs.general.show_english_labels).into_owned();
            mac_layout(&native_quit(bar), &LayoutOptions::new("FilmCraft").label(&label))
        });
        for clash in clashes {
            log::warn!("the {} shortcut clashes with {}: {}", clash.shortcut.portable(), clash.system, clash.resolution);
        }
        clicks = native.take_clicks(ctx);
    }
    if !clicks.is_empty() {
        // Keep native history outcomes pending until the UI pass has finished handling
        // anything that could replace the current document.
        let was_collecting = std::mem::replace(&mut app.collecting_history_feedback, true);
        let invoked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for command in clicks {
                if let Err(e) = menus::invoke(app, ctx, &command.id, command.params) {
                    app.ui.status = e;
                }
            }
        }));
        app.collecting_history_feedback = was_collecting;
        if let Err(payload) = invoked {
            std::panic::resume_unwind(payload);
        }
    }
}

/// `bar` for the native menu, with the app's Quit item (`app.quit`, tagged [`ItemRole::Quit`]) running the menu's
/// built-in Quit, which asks the root window to close as `app.quit` does. The native menu holds back the app's own
/// commands while the window's input is dropped, a file dialog holding the app modal among them (#2018); the
/// built-in Quit still runs, so Quit works while a dialog is open, as on macOS.
fn native_quit(bar: &MenuBar) -> MenuBar {
    fn walk(nodes: &mut [craft::menu::Node], quit: &craft::menu::CommandRef) {
        for node in nodes {
            match node {
                craft::menu::Node::Item(item) if item.command.id == "app.quit" && item.command.params.is_null() => item.command = quit.clone(),
                craft::menu::Node::Submenu { children, .. } => walk(children, quit),
                _ => {}
            }
        }
    }
    let mut bar = bar.clone();
    let quit = craft::menu::Builtin::Quit.command();
    for menu in &mut bar.menus {
        walk(&mut menu.children, &quit);
    }
    bar
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use craft::menu::{Backend, CommandRef, Dispatch, Event, Item, ItemRole, LayoutOptions, NativeMenu, mac_layout, web_layout};

    use super::*;

    fn default_app() -> FilmcraftApp {
        FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default())
    }

    /// A native backend that records the last menu bar and delivers queued events once.
    struct Recorder(Rc<RefCell<Option<MenuBar>>>, Vec<Event>);

    impl Backend for Recorder {
        fn sync(&mut self, bar: &MenuBar) {
            *self.0.borrow_mut() = Some(bar.clone());
        }
        fn drain(&mut self) -> Vec<Event> {
            std::mem::take(&mut self.1)
        }
        fn attach(&mut self, _dispatch: Dispatch) {}
    }

    #[test]
    fn native_undo_waits_for_the_document_checked_ui_flush() {
        use craft::ui::runtime::frame::{take_output, will_rerun};
        use craft::ui::testing::{Frames, layout::measured_block};
        use serde_json::json;

        let _english = crate::i18n::English::hold();
        for (layout_rerun, replace_document, redo_replacement, expected) in
            [(false, false, false, Some("Edit undone")), (false, true, false, None), (false, true, true, Some("Edit redone")), (true, true, false, None)]
        {
            let ctx = egui::Context::default();
            let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
            app.session.execute("file.openDemoProject", json!({})).unwrap();
            let previous_mark = app.session.active_sequence().unwrap().mark_in;
            app.session.execute("markers.markIn", json!({"seconds": 1.0})).unwrap();
            assert_ne!(app.session.active_sequence().unwrap().mark_in, previous_mark);
            let previous_epoch = app.session.document_epoch;

            let events = vec![Event::Click(CommandRef::new("edit.undo"))];
            app.native_menu = Some(NativeMenu::new(Box::new(Recorder(Rc::new(RefCell::new(None)), events))));
            sync(&mut app, &ctx);
            assert_eq!(app.session.active_sequence().unwrap().mark_in, previous_mark, "native Undo changed the project");
            assert!(app.timeline_history_feedback.is_some(), "native Undo queues feedback until the end of the UI pass");
            assert!(take_output(&ctx).announcements.is_empty(), "native menu sync does not publish the pending feedback");

            let mut frames = Frames::over(ctx.clone());
            let passes = frames.frame(vec![], |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() == 0 {
                    if layout_rerun {
                        measured_block(ui, "history feedback layout", egui::vec2(20.0, 20.0));
                        assert!(!ctx.will_discard(), "Craft defers its layout discard until the end hook");
                    } else {
                        ctx.request_discard("test the history feedback boundary");
                        assert!(ctx.will_discard());
                    }
                    assert!(will_rerun(ctx), "the first pass will run again");
                    menus::flush_timeline_history_feedback(&mut app, ctx);
                    assert!(app.timeline_history_feedback.is_some(), "a discarded pass keeps the pending Undo");
                    assert!(take_output(ctx).announcements.is_empty(), "a discarded pass publishes no Undo");
                    return;
                }
                if replace_document {
                    app.session.execute("file.newProject", json!({"name": "Replacement", "force": true})).unwrap();
                    assert_ne!(app.session.document_epoch, previous_epoch);
                }
                if redo_replacement {
                    app.session.execute("file.openDemoProject", json!({})).unwrap();
                    let initial_mark = app.session.active_sequence().unwrap().mark_in;
                    app.session.execute("markers.markIn", json!({"seconds": 1.0})).unwrap();
                    let new_mark = app.session.active_sequence().unwrap().mark_in;
                    assert_ne!(new_mark, initial_mark);
                    app.session.execute("edit.undo", json!({})).unwrap();
                    assert_eq!(app.session.active_sequence().unwrap().mark_in, initial_mark);
                    let events = vec![Event::Click(CommandRef::new("edit.redo"))];
                    app.native_menu = Some(NativeMenu::new(Box::new(Recorder(Rc::new(RefCell::new(None)), events))));
                    sync(&mut app, ctx);
                    assert_eq!(app.session.active_sequence().unwrap().mark_in, new_mark, "native Redo changed the replacement project");
                    assert!(take_output(ctx).announcements.is_empty(), "native Redo also waits for the accepted pass");
                }
                menus::flush_timeline_history_feedback(&mut app, ctx);
            });
            assert_eq!(passes, 2, "the requested layout rerun is taken exactly once");
            assert!(app.timeline_history_feedback.is_none());
            let published = take_output(&ctx).announcements;
            assert_eq!(
                published.iter().map(String::as_str).collect::<Vec<_>>(),
                expected.into_iter().collect::<Vec<_>>(),
                "only successful history actions in the accepted document are announced"
            );
        }
    }

    #[test]
    fn native_history_batches_only_successful_clicks() {
        use craft::ui::runtime::frame::take_output;
        use serde_json::json;

        let _english = crate::i18n::English::hold();
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        app.ui.mode = crate::state::Mode::Edit;
        app.ui.focused = PanelKind::Timeline;
        let marks = |app: &FilmcraftApp| {
            let sequence = app.session.active_sequence().unwrap();
            (sequence.mark_in, sequence.mark_out)
        };
        let before = marks(&app);
        app.session.execute("markers.markIn", json!({"seconds": 1.0})).unwrap();
        app.session.execute("markers.markOut", json!({"seconds": 2.0})).unwrap();
        let edited = marks(&app);
        assert_ne!(edited.0, before.0, "the fixture changes Mark In");
        assert_ne!(edited.1, before.1, "the fixture changes Mark Out");

        for (command, clicks, expected_marks, expected_notice) in [("edit.undo", 2, before, "Undo 2 times"), ("edit.redo", 3, edited, "Redo 2 times")] {
            let events = (0..clicks).map(|_| Event::Click(CommandRef::new(command))).collect();
            app.native_menu = Some(NativeMenu::new(Box::new(Recorder(Rc::new(RefCell::new(None)), events))));
            sync(&mut app, &ctx);
            assert_eq!(marks(&app), expected_marks, "{command} applies both edits");
            assert!(take_output(&ctx).announcements.is_empty(), "native sync leaves {command} feedback pending");
            menus::flush_timeline_history_feedback(&mut app, &ctx);
            assert_eq!(take_output(&ctx).announcements, [expected_notice], "announce only the two changes for {command}");
        }
    }

    /// #1953: while a graphic's text is edited its Copy, Cut, Paste and Select All stay enabled in the
    /// native menu whatever the project allows, and Undo stays the project's.
    #[test]
    fn native_edit_items_stay_enabled_while_a_graphic_text_is_edited() {
        let ctx = egui::Context::default();
        let mut app = default_app();
        assert!(app.session.project.items.is_empty() && !app.session.is_enabled("edit.copy"), "the premise: nothing to copy");
        app.ui.gfx_edit = Some(Default::default());
        let seen = Rc::new(RefCell::new(None));
        app.native_menu = Some(NativeMenu::new(Box::new(Recorder(seen.clone(), Vec::new()))));
        sync(&mut app, &ctx);
        let bar = seen.borrow().clone().expect("the native menu was synced");
        for id in ["edit.copy", "edit.cut", "edit.paste", "edit.selectAll"] {
            assert!(bar.find(&CommandRef::new(id)).is_some_and(|it| it.enabled), "{id} is enabled");
        }
        let undo = bar.find(&CommandRef::new("edit.undo")).expect("Undo is in the bar");
        assert_eq!(undo.enabled, app.session.is_enabled("edit.undo"));
    }

    /// #6225: the native bar used to update only items present at launch. The Mac backend
    /// needs a new structure key for each save, even with the same document open.
    #[test]
    fn native_workspaces_menu_tracks_two_saves_and_a_switch_without_restarting() {
        let _english = crate::i18n::English::hold();
        let ctx = egui::Context::default();
        let mut app = default_app();
        let seen = Rc::new(RefCell::new(None));
        app.native_menu = Some(NativeMenu::new(Box::new(Recorder(seen.clone(), Vec::new()))));
        let snapshot = |app: &mut FilmcraftApp| {
            sync(app, &ctx);
            seen.borrow().clone().expect("native menu")
        };
        let check = |bar: &MenuBar, name: &str, current: bool| {
            let items = rows(bar, &["Window", "Workspaces"]);
            let item = items
                .iter()
                .find_map(|n| match n {
                    Node::Item(it) if it.label == name => Some(it),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{name} missing from Window > Workspaces"));
            assert!(item.enabled);
            assert_eq!(item.kind, craft::menu::ItemKind::Check(current));
        };
        let mut bar = snapshot(&mut app);
        for name in ["YouTube", "Reels"] {
            let before = craft::menu::structure_key(&bar);
            menus::invoke(&mut app, &ctx, "window.workspace.saveAs", serde_json::json!({"name": name})).unwrap();
            bar = snapshot(&mut app);
            assert_ne!(craft::menu::structure_key(&bar), before, "saving {name} must rebuild the native menu");
            check(&bar, name, true);
        }
        check(&bar, "YouTube", false);
        let youtube = bar.find(&CommandRef::new("window.workspace.youtube")).unwrap();
        menus::invoke(&mut app, &ctx, &youtube.command.id, youtube.command.params.clone()).unwrap();
        assert_eq!(app.ui.workspace, "YouTube");
        bar = snapshot(&mut app);
        check(&bar, "YouTube", true);
        check(&bar, "Reels", false);
    }

    /// The shipped menu is English after the interface switched language on the same thread, which keeps its own.
    #[test]
    fn the_shipped_menu_is_english_whatever_the_interface_shows() {
        let _english = crate::i18n::English::hold();
        let german = crate::i18n::code_lang("de").expect("German is offered");
        crate::i18n::set_lang(&egui::Context::default(), german);
        let menu = shipped();
        let open = menu.iter().find(|it| it.id == "file.open").expect("File ▸ Open Project…");
        assert_eq!((open.path[0].as_str(), open.label.as_str()), ("File", "Open Project…"));
        assert_eq!(crate::i18n::lang(), german, "the interface keeps its language");
    }

    /// The rows of the submenu `path` (titles by their English names) of `bar`, in order.
    fn rows<'a>(bar: &'a MenuBar, path: &[&str]) -> Vec<&'a Node> {
        let name = |label: &'a str, english: &'a Option<String>| english.as_deref().unwrap_or(label);
        let Some(menu) = bar.menus.iter().find(|m| name(&m.title, &m.english) == path[0]) else { return Vec::new() };
        let mut nodes: Vec<&Node> = menu.children.iter().collect();
        for step in &path[1..] {
            let Some(children) = nodes.iter().find_map(|n| match n {
                Node::Submenu { label, english, children, .. } if name(label, english) == *step => Some(children),
                _ => None,
            }) else {
                return Vec::new();
            };
            nodes = children.iter().collect();
        }
        nodes
    }

    /// The shipped bar: hundreds of rows, Save in File, and Window ▸ Workspaces lists every
    /// built-in workspace before the layout commands.
    #[test]
    fn default_menu_items_are_the_shipped_menu_bar() {
        let _english = crate::i18n::English::hold();
        let bar = build(&default_app());
        assert!(bar.items().len() > 300, "{} items", bar.items().len());
        assert!(rows(&bar, &["File"]).iter().any(|n| matches!(n, Node::Item(it) if it.command.id == "file.save")), "Save is in File");
        let ws = rows(&bar, &["Window", "Workspaces"]);
        let position = |pred: &dyn Fn(&Item) -> bool| {
            ws.iter().position(|n| match n {
                Node::Item(it) => pred(it),
                _ => false,
            })
        };
        for name in crate::dock::WORKSPACES {
            assert!(position(&|it: &Item| it.english.as_deref().unwrap_or(&it.label) == name).is_some(), "no workspace {name}");
        }
        assert!(
            position(&|it: &Item| it.command.id == "window.workspace.linedscript" && it.english.as_deref().unwrap_or(&it.label) == "Lined Script").is_some(),
            "Window ▸ Workspaces lists Lined Script"
        );
        let editing = position(&|it: &Item| it.english.as_deref().unwrap_or(&it.label) == "Editing");
        let reset = position(&|it: &Item| it.command.id == "window.workspace.reset");
        assert!(matches!((editing, reset), (Some(e), Some(r)) if e < r), "workspaces come before the layout commands: {editing:?} {reset:?}");
    }

    #[test]
    fn quit_is_discoverable_on_desktop_without_changing_mac_or_web_routes() {
        let bar = build(&default_app());

        #[cfg(all(not(target_arch = "wasm32"), not(target_os = "macos")))]
        {
            let quit = list(&bar).into_iter().find(|item| item.id == "app.quit").expect("desktop File ▸ Quit FilmCraft");
            assert_eq!(quit.path, vec!["File".to_owned()]);
            assert_eq!(quit.label, "Quit FilmCraft");
            assert_eq!(
                crate::panels::keyboard::COMMANDS.iter().find(|command| command.id == "app.quit").and_then(|command| command.shortcut),
                Some("Cmd+Q"),
                "the visible item reuses the existing command and shortcut"
            );
        }

        #[cfg(any(target_arch = "wasm32", target_os = "macos"))]
        assert!(bar.find(&CommandRef::new("app.quit")).is_none(), "the raw bar does not add a duplicate Mac or no-op Web row");

        let web = web_layout(&bar, &LayoutOptions::new("FilmCraft")).bar;
        assert!(web.items().into_iter().all(|item| item.role != Some(ItemRole::Quit)), "the web layout has no Quit action");

        let mac = mac_layout(&native_quit(&bar), &LayoutOptions::new("FilmCraft")).bar;
        assert_eq!(mac.items().into_iter().filter(|item| item.role == Some(ItemRole::Quit)).count(), 1, "macOS keeps one app-menu Quit");
        assert!(rows(&mac, &["File"]).iter().all(|node| !matches!(node, Node::Item(item) if item.role == Some(ItemRole::Quit))));
    }

    /// Edit ▸ Label rows carry the colour Settings ▸ Labels gives the label now; other Edit rows
    /// carry none.
    #[test]
    fn edit_label_menu_swatch_uses_current_custom_palette() {
        let mut app = default_app();
        let iris = |app: &FilmcraftApp| build(app).find(&CommandRef::new("edit.label.iris")).map(|it| it.swatch);
        let before = iris(&app);
        assert!(before.is_some_and(|s| s.is_some()), "the premise: Iris has a row and a swatch");
        let key = filmcraft_engine::settings::label_id(filmcraft_project::Label::Iris);
        app.session.prefs.labels.colors.get_mut(&key).expect("Iris has a colour").color = "#12ab34".into();
        let after = iris(&app);
        assert!(after.is_some_and(|s| s.is_some()) && after != before, "{before:?} -> {after:?}");
        assert!(build(&app).find(&CommandRef::new("edit.undo")).is_some_and(|it| it.swatch.is_none()));
    }

    /// Clip ▸ Link shows "Unlink" while any selected clip is linked (#1103), so the label says
    /// what Cmd+L will do; an unlinked selection shows "Link" again.
    #[test]
    fn clip_link_menu_label_follows_the_selection() {
        use serde_json::json;

        let _english = crate::i18n::English::hold();
        let mut app = default_app();
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        let label = |app: &FilmcraftApp| build(app).find(&CommandRef::new("clip.link")).map(|it| it.label.clone()).unwrap_or_default();
        assert_eq!(label(&app), "Link", "nothing selected yet");
        let q = app.session.active_sequence().unwrap().clone();
        let linked = q.all_tracks().flat_map(|t| &t.items).find(|i| i.link.is_some()).unwrap().id;
        let unlinked = q.all_tracks().flat_map(|t| &t.items).find(|i| i.link.is_none()).unwrap().id;
        app.session.execute("timeline.select", json!({"clips": [linked.0]})).unwrap();
        assert_eq!(label(&app), "Unlink", "a linked selection unlinks");
        app.session.execute("timeline.select", json!({"clips": [unlinked.0], "add": true})).unwrap();
        assert_eq!(label(&app), "Unlink", "an unlinked clip among them still unlinks (#1103)");
        app.session.execute("timeline.select", json!({"clips": [unlinked.0]})).unwrap();
        assert_eq!(label(&app), "Link", "an unlinked selection links");
    }

    /// A-2: the catalog's revision is the cache key of the keymap and the menu.
    #[test]
    fn the_catalog_revision_moves_with_the_shortcuts_and_the_language_only() {
        use crate::i18n::{I18N, set_lang};
        let _english = crate::i18n::English::hold();
        let ctx = egui::Context::default();
        let mut app = default_app();
        let generation = |app: &FilmcraftApp| menus::catalog(app).expect("the catalog builds").generation();
        let first = generation(&app);
        assert_eq!(generation(&app), first, "nothing changed");
        app.session.shortcuts.notify_changed();
        let edited = generation(&app);
        assert_ne!(edited, first, "a shortcut edit");
        set_lang(&ctx, I18N.from_code("fr").expect("French is offered"));
        let french = generation(&app);
        assert_ne!(french, edited, "a language change");
    }

    /// The Tools panel shows each tool's command icon and falls back to an ellipsis without one:
    /// every tool's command, whether the shortcuts catalog or the tool table defines it, carries
    /// a glyph the icon set has.
    #[test]
    fn every_tool_command_carries_a_glyph_of_the_icon_set() {
        use craft::behavior::IconId;
        use craft::ui::primitives::has_icon;
        let catalog = menus::catalog(&default_app()).expect("the catalog builds");
        for tool in crate::state::Tool::ALL {
            let def = catalog.defs().iter().find(|def| def.command.id == tool.command_id()).expect("every tool has a command");
            let icon = def.icon.clone().unwrap_or_else(|| panic!("{tool:?}'s command has no icon"));
            assert!(has_icon(&IconId::from(icon.clone())), "{tool:?}'s icon {icon} is in the icon set");
        }
    }
}
