//! Sequence tabs in the Timeline group header.

use craft::ui::docking;
use craft::ui::tabs::{DocumentTab, DocumentTabs, DocumentTabsEvent, TabAlign, TabCloses};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::PanelKind;

/// Shows the strip of the `open` sequences (id and name) with `active` selected for `pane`, and
/// returns what the user did.
pub fn show(ui: &mut egui::Ui, _app: &FilmcraftApp, open: &[(u64, String)], active: Option<u64>) -> Vec<DocumentTabsEvent<u64>> {
    show_for(ui, _app, open, active, PanelKind::Timeline)
}

/// Shows the sequence tab strip for `pane` (`Timeline` or `Timeline2`).
pub fn show_for(ui: &mut egui::Ui, _app: &FilmcraftApp, open: &[(u64, String)], active: Option<u64>, pane: PanelKind) -> Vec<DocumentTabsEvent<u64>> {
    let prefix = if pane == PanelKind::Timeline2 { "timeline2" } else { "timeline" };
    let tabs: Vec<DocumentTab<u64>> =
        open.iter().map(|(id, name)| DocumentTab::new(*id, name.clone()).closable(true).key(format!("{prefix}.tab.{id}")).list_key(id.to_string())).collect();
    // The tabs follow the Timeline tab at the header's start, so a sequence's name reads after "Timeline" (a review
    // asked for it over production's tabs at the header's end); the shown tab alone shows its ×, before its name, as
    // production's did.
    let strip = DocumentTabs::new(tl!("Sequences"), &tabs)
        .automation_key(format!("{prefix}.tabs"))
        .reorderable(true)
        .wheel_selects(true)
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

/// Shows sequence `id` in `pane`: activates the panel, focuses it, and opens the sequence unless
/// it is shown.
fn show_sequence(app: &mut FilmcraftApp, pane: PanelKind, id: u64) -> Result<Value, String> {
    if let Err(error) = app.apply_dock(craft::behavior::dock::Action::activate(pane)) {
        app.ui.status = error;
    }
    app.focus_timeline_pane(pane, Some(filmcraft_project::ItemId(id)));
    Ok(Value::Null)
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

/// Applies the events the sequence tabs reported for `Timeline` or `Timeline2`.
pub fn apply(app: &mut FilmcraftApp, ctx: &egui::Context, events: Vec<(PanelKind, DocumentTabsEvent<u64>)>) {
    for (pane, event) in events {
        let result = match event {
            DocumentTabsEvent::Selected(id) | DocumentTabsEvent::Picked(id) => show_sequence(app, pane, id),
            DocumentTabsEvent::DragStarted(id) => {
                // Remember the sequence previously shown in `pane` before switching, so dragging a
                // primary Timeline tab downward can keep `Timeline` on its previous sequence and
                // open the dragged sequence in `Timeline2` without touching `Timeline` when a tab
                // is dragged from `Timeline2`.
                let prev = app.timeline_pane_sequence(pane);
                app.tab_split_drag = Some((pane, filmcraft_project::ItemId(id), prev));
                show_sequence(app, pane, id)
            }
            DocumentTabsEvent::CloseRequested(id) => {
                let res = app.session.execute("sequence.close", json!({"item": id})).map_err(|error| error.to_string());
                if res.is_ok() {
                    let closed = filmcraft_project::ItemId(id);
                    if !app.session.state.open_sequences.contains(&closed) {
                        let fallback = app.session.state.active_sequence.map(|s| s.0);
                        if app.ui.timeline1_sequence == Some(id) {
                            app.ui.timeline1_sequence = fallback;
                        }
                        if app.ui.timeline2_sequence == Some(id) {
                            app.ui.timeline2_sequence = fallback;
                        }
                    }
                }
                res
            }
            DocumentTabsEvent::Reordered { documents, before, .. } => move_tabs(app, &documents, before),
            DocumentTabsEvent::ContextMenu(request) => {
                let shown = show_sequence(app, pane, request.key);
                docking::open_panel_menu(ctx, pane, request.at);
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

/// Complete a downward sequence-tab drag off the primary Timeline's tab strip by opening
/// `Timeline2` below `Timeline` with the dragged sequence while keeping `Timeline` on its previous
/// sequence. Dragging from `Timeline2` never overwrites `Timeline`'s sequence.
pub fn finish_split_drag(app: &mut FilmcraftApp, ctx: &egui::Context) {
    use crate::dock::LayoutExt as _;
    let Some((source_pane, dragged, prev_seq)) = app.tab_split_drag else {
        return;
    };
    if ctx.input(|i| i.pointer.primary_down()) {
        return;
    }
    app.tab_split_drag = None;
    if source_pane != PanelKind::Timeline || app.ui.dock.contains(&PanelKind::Timeline2) {
        return;
    }
    let Some(pos) = ctx.pointer_latest_pos() else {
        return;
    };
    let Some(tl_rect) = app.tl.panel_rect else {
        return;
    };
    if pos.x >= tl_rect.min.x && pos.x <= tl_rect.max.x && pos.y >= tl_rect.center().y && pos.y <= tl_rect.max.y {
        let keep = prev_seq.filter(|&p| p != dragged).unwrap_or(dragged);
        app.ui.timeline1_sequence = Some(keep.0);
        app.ui.timeline2_sequence = Some(dragged.0);
        app.ui.dock.open_second_timeline(craft::behavior::DockSide::Bottom);
        app.focus_timeline_pane(PanelKind::Timeline2, Some(dragged));
        let _ = app.apply_dock(craft::behavior::dock::Action::activate(PanelKind::Timeline2));
        ctx.request_repaint();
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
