//! The open Lined Script documents, one tab each, in the dock's document tab strip. Help's tab (#5364) has no project
//! item: it shows the practice script, and opens when no script is open.
//!
//! Automation keys: `script.tabs`, `script.tab.<item>` (`script.tab.help` for Help) and its close button
//! `script.tab.<item>.close`.

use craft::ui::tabs::{DocumentTab, DocumentTabs, DocumentTabsEvent, TabCloses};
use filmcraft_project::ItemId;
use serde::{Deserialize, Serialize};

use super::{FilmcraftApp, ScriptUi, practice};

/// One open document's view: what it keeps while another tab is shown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct ScriptTab {
    pub(super) item: Option<u64>,
    pub(super) selected_lines: Option<(u64, u64)>,
    pub(super) take_scroll: f32,
    /// The points of rows above the view.
    pub(super) rows_scroll: f32,
}

impl ScriptUi {
    /// Opens a tab for `item` (Help for `None`) after the others, when it has none.
    pub(super) fn ensure_tab(&mut self, item: Option<u64>) {
        if !self.tabs.iter().any(|tab| tab.item == item) {
            self.tabs.push(ScriptTab { item, ..Default::default() });
        }
    }
}

/// Shows `item`'s tab, or Help's for `None` (a fresh practice script unless Help already shows), and records the
/// open tabs in the project's view.
pub(crate) fn activate(app: &mut FilmcraftApp, item: Option<u64>) {
    if item.is_some() {
        app.ui.script.open_document(item);
    } else if !app.ui.script.practicing {
        practice::open(app);
    }
    remember_tabs(app);
}

/// The open tabs and the shown one, in the project's view, which is saved beside the project.
fn remember_tabs(app: &mut FilmcraftApp) {
    let state = &app.ui.script;
    let view = &mut app.session.state.script_tabs;
    view.open.clear();
    view.open.extend(state.tabs.iter().map(|tab| tab.item.map(ItemId)));
    view.active = state.item.map(ItemId);
}

/// Drops the tabs of scripts that are gone. When the shown script went with them, shows the last remaining tab (Help
/// when that is Help's tab, or when no tab remains); Help stays shown only when it was shown and its tab is open.
pub(super) fn reconcile(app: &mut FilmcraftApp) {
    let project = &app.session.project;
    let exists = |id| project.item(ItemId(id)).is_some_and(|item| item.as_script().is_some());
    let state = &mut app.ui.script;
    let before = state.tabs.len();
    state.tabs.retain(|tab| tab.item.is_none_or(exists));
    if state.item.is_some_and(exists) {
        // Older saved views keep only the shown item.
        state.ensure_tab(state.item);
        if state.tabs.len() != before {
            remember_tabs(app);
        }
    } else if !state.practicing {
        let help_open = state.tabs.iter().any(|tab| tab.item.is_none());
        let next = if state.item.is_none() && help_open { None } else { state.tabs.last().and_then(|tab| tab.item) };
        activate(app, next);
    } else if state.tabs.len() != before {
        remember_tabs(app);
    }
}

/// Closes `item`'s tab; closing the shown one shows the tab that took its place, else the last.
fn close(app: &mut FilmcraftApp, item: Option<u64>) {
    let state = &mut app.ui.script;
    let Some(index) = state.tabs.iter().position(|tab| tab.item == item) else { return };
    state.tabs.remove(index);
    if state.item == item {
        let next = state.tabs.get(index).or_else(|| state.tabs.last()).and_then(|tab| tab.item);
        activate(app, next);
    } else {
        remember_tabs(app);
    }
}

/// The tab strip over the panel: select, close (the shown tab's close button sits before its title), and reorder by
/// drag or the framework strip's Cmd+] and Cmd+[ (Ctrl off macOS), the framework's tab-move keys. A switch away from a row being edited
/// first commits the row, and stays put when that fails.
pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    // Help closes only while another tab stays open to show.
    let can_close_help = app.ui.script.tabs.len() > 1;
    let tabs: Vec<DocumentTab<Option<u64>>> = app
        .ui
        .script
        .tabs
        .iter()
        .map(|tab| {
            let name = match tab.item {
                Some(id) => app.session.project.item(ItemId(id)).map_or_else(String::new, |item| item.name.clone()),
                None => tl!("Help").to_owned(),
            };
            let key = tab.item.map_or_else(|| "help".to_owned(), |id| id.to_string());
            DocumentTab::new(tab.item, name).key(format!("script.tab.{key}")).closable(tab.item.is_some() || can_close_help)
        })
        .collect();
    if tabs.is_empty() {
        return;
    }
    let active = app.ui.script.item;
    let out = DocumentTabs::new(tl!("Open scripts"), &tabs)
        .selected(active)
        .closes(TabCloses::ShownBeforeTitle)
        .reorderable(true)
        .automation_key("script.tabs")
        .show(ui);
    for event in out.events {
        match event {
            DocumentTabsEvent::Selected(item) | DocumentTabsEvent::Picked(item) => {
                if item != app.ui.script.item && super::finish_script_fields(app) {
                    activate(app, item);
                }
            }
            DocumentTabsEvent::CloseRequested(item) => {
                if item != app.ui.script.item || super::finish_script_fields(app) {
                    close(app, item);
                }
            }
            DocumentTabsEvent::Reordered { documents, before, .. } => {
                let tabs = &mut app.ui.script.tabs;
                let mut moved: Vec<ScriptTab> = Vec::with_capacity(documents.len());
                for item in &documents {
                    if let Some(at) = tabs.iter().position(|tab| tab.item == *item) {
                        moved.push(tabs.remove(at));
                    }
                }
                let at = before.and_then(|before| tabs.iter().position(|tab| tab.item == before)).unwrap_or(tabs.len());
                tabs.splice(at..at, moved);
                remember_tabs(app);
                // The tab you move is the one you're working with: it shows, as production's strip shows a moved tab.
                if let [item] = documents.as_slice()
                    && *item != app.ui.script.item
                    && super::finish_script_fields(app)
                {
                    activate(app, *item);
                }
            }
            _ => {}
        }
    }
}
