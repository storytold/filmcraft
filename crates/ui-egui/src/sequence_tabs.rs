//! Sequence tabs in the Timeline group header (tl.A9).

use craft::ui::contract::{ShowContainer as _, Sizing};
use craft::ui::docking;
use craft::ui::layout::RowAlign;
use craft::ui::layout_components::Row;
use craft::ui::tabs::{DocumentTab, DocumentTabs, DocumentTabsEvent, TabCloses};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::PanelKind;

/// Shows the strip of the `open` sequences (id and name) with `active` selected, and returns what the user did.
pub fn show(ui: &mut egui::Ui, _app: &FilmcraftApp, open: &[(u64, String)], active: Option<u64>) -> Vec<DocumentTabsEvent<u64>> {
    let tabs: Vec<DocumentTab<u64>> =
        open.iter().map(|(id, name)| DocumentTab::new(*id, name.clone()).closable(true).key(format!("timeline.tab.{id}")).list_key(id.to_string())).collect();
    // The strip takes its tabs' width at the header's end, as production set its sequence tabs against the row's end;
    // the shown tab alone shows its ×, before its name, as production's did.
    let strip = || {
        let strip = DocumentTabs::new(tl!("Sequences"), &tabs)
            .automation_key("timeline.tabs")
            .reorderable(true)
            .wheel_selects(true)
            .sizing(Sizing::Content)
            .closes(TabCloses::ShownBeforeTitle);
        match active {
            Some(active) => strip.selected(active),
            None => strip,
        }
    };
    let mut events = Vec::new();
    Row::new().fill_width().align(RowAlign::End).show(ui, |ui, _| events = strip().show(ui).events);
    events
}

/// The Timeline group's title: the active sequence's name, or a note that none is open.
pub fn label(open: &[(u64, String)], active: Option<u64>) -> String {
    active
        .and_then(|id| open.iter().find(|(open_id, _)| *open_id == id))
        .map(|(_, name)| name.clone())
        .unwrap_or_else(|| tl!("Timeline: (no sequences)").into())
}

/// Shows sequence `id` in the Timeline: activates the panel, focuses it, and opens the sequence unless it is shown.
fn show_sequence(app: &mut FilmcraftApp, id: u64) -> Result<Value, String> {
    if let Err(error) = app.apply_dock(craft::behavior::dock::Action::activate(PanelKind::Timeline)) {
        app.ui.status = error;
    }
    app.ui.focused = PanelKind::Timeline;
    if app.session.state.active_sequence.map(|item| item.0) == Some(id) {
        Ok(Value::Null)
    } else {
        app.session.execute("sequence.open", json!({"item": id})).map_err(|error| error.to_string())
    }
}

/// Moves `documents`, in display order, to sit before `before` (last when `None`). The index of each is
/// `base + i`, `base` being where `before` stands among the tabs once every moved one is taken out, since
/// `sequence.moveTab` removes the tab and then inserts it at the index.
fn move_tabs(app: &mut FilmcraftApp, documents: &[u64], before: Option<u64>) -> Result<Value, String> {
    let rest: Vec<u64> = app.session.state.open_sequences.iter().map(|item| item.0).filter(|id| !documents.contains(id)).collect();
    let base = before.and_then(|before| rest.iter().position(|id| *id == before)).unwrap_or(rest.len());
    for (offset, id) in documents.iter().enumerate() {
        app.session.execute("sequence.moveTab", json!({"item": id, "index": base + offset})).map_err(|error| error.to_string())?;
    }
    Ok(Value::Null)
}

/// Applies the events the sequence tabs reported.
pub fn apply(app: &mut FilmcraftApp, ctx: &egui::Context, events: Vec<DocumentTabsEvent<u64>>) {
    for event in events {
        let result = match event {
            DocumentTabsEvent::Selected(id) | DocumentTabsEvent::Picked(id) | DocumentTabsEvent::DragStarted(id) => show_sequence(app, id),
            DocumentTabsEvent::CloseRequested(id) => app.session.execute("sequence.close", json!({"item": id})).map_err(|error| error.to_string()),
            DocumentTabsEvent::Reordered { documents, before, .. } => move_tabs(app, &documents, before),
            DocumentTabsEvent::ContextMenu(request) => {
                let shown = show_sequence(app, request.key);
                docking::open_panel_menu(ctx, PanelKind::Timeline, request.at);
                shown
            }
            // The old strip had no such events: tabs neither activate, take drops, tear off nor take files.
            _ => continue,
        };
        if let Err(error) = result {
            app.ui.status = error;
        }
    }
}
