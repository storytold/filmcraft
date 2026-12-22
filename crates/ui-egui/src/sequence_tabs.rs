//! Sequence tabs in the Timeline group header.

use craft::ui::docking;
use craft::ui::tabs::{DocumentTab, DocumentTabs, DocumentTabsEvent, TabAlign, TabCloses};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::PanelKind;

/// Shows the strip of the `open` sequences (id and name) with `active` selected, and returns what the user did.
pub fn show(ui: &mut egui::Ui, _app: &FilmcraftApp, open: &[(u64, String)], active: Option<u64>) -> Vec<DocumentTabsEvent<u64>> {
    let tabs: Vec<DocumentTab<u64>> =
        open.iter().map(|(id, name)| DocumentTab::new(*id, name.clone()).closable(true).key(format!("timeline.tab.{id}")).list_key(id.to_string())).collect();
    // The tabs follow the Timeline tab at the header's start, so a sequence's name reads after "Timeline" (a review
    // asked for it over production's tabs at the header's end); the shown tab alone shows its ×, before its name, as
    // production's did. A click on a tab leaves the key focus where it is: a focused tab took Left and Right as
    // moves along the strip, so the step keys went dead right after switching sequences.
    let strip = DocumentTabs::new(tl!("Sequences"), &tabs)
        .automation_key("timeline.tabs")
        .reorderable(true)
        .wheel_selects(true)
        .keeps_focus(true)
        .closes(TabCloses::ShownBeforeTitle)
        .align(TabAlign::Start);
    match active {
        Some(active) => strip.selected(active),
        None => strip,
    }
    .show(ui)
    .events
}

/// The Timeline group's title: the active sequence's name, or a note that none is open.
pub fn label(open: &[(u64, String)], active: Option<u64>) -> String {
    active
        .and_then(|id| open.iter().find(|(open_id, _)| *open_id == id))
        .map(|(_, name)| name.clone())
        .unwrap_or_else(|| tl!("Timeline: (no sequences)").into())
}

/// Shows sequence `id` in the Timeline: activates the panel, gives it the keys, and opens the sequence unless it is
/// shown.
fn show_sequence(app: &mut FilmcraftApp, id: u64) -> Result<Value, String> {
    if let Err(error) = app.apply_dock(craft::behavior::dock::Action::activate(PanelKind::Timeline)) {
        app.ui.status = error;
    }
    app.focus_panel(PanelKind::Timeline);
    if app.session.state.active_sequence.map(|item| item.0) == Some(id) {
        Ok(Value::Null)
    } else {
        app.session.execute("sequence.open", json!({"item": id})).map_err(|error| error.to_string())
    }
}

/// Moves `documents`, in display order, to sit before `before` (last when `None`). Each goes just before `before`
/// in turn, so they keep their order after the ones moved earlier. `sequence.moveTab` removes the tab and then
/// inserts it at the index, so the index is where `before` stands among the tabs without the moved one, in the
/// order as it is before that move.
fn move_tabs(app: &mut FilmcraftApp, documents: &[u64], before: Option<u64>) -> Result<Value, String> {
    for id in documents {
        let rest: Vec<u64> = app.session.state.open_sequences.iter().map(|item| item.0).filter(|other| other != id).collect();
        let index = before.and_then(|before| rest.iter().position(|other| *other == before)).unwrap_or(rest.len());
        app.session.execute("sequence.moveTab", json!({"item": id, "index": index})).map_err(|error| error.to_string())?;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A reorder of several tabs puts them, in their order, just before the tab they were dropped on, or last.
    #[test]
    fn several_tabs_move_together_in_their_order() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        let mut open =
            |name: &str| app.session.execute("file.newSequence", json!({"name": name})).ok().and_then(|r| r["sequence"].as_u64()).unwrap_or_default();
        let [a, b, c, d, e] = ["A", "B", "C", "D", "E"].map(&mut open);
        let order = |app: &FilmcraftApp| app.session.state.open_sequences.iter().map(|item| item.0).collect::<Vec<_>>();
        assert_eq!(order(&app), [a, b, c, d, e]);
        move_tabs(&mut app, &[a, b], Some(e)).unwrap();
        assert_eq!(order(&app), [c, d, a, b, e], "before E, in their order");
        move_tabs(&mut app, &[d, a], None).unwrap();
        assert_eq!(order(&app), [c, b, e, d, a], "last, in their order");
        move_tabs(&mut app, &[e, a], Some(c)).unwrap();
        assert_eq!(order(&app), [e, a, c, b, d], "first, from after the anchor");
    }
}
