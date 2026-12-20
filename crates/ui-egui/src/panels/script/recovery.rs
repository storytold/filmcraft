//! Recovery of offline or deleted Script sources uses the same reviewed, undoable rebind command.

use craft::ui::contract::Entry;

use super::{FilmcraftApp, ItemId, ItemKind, MenuAct, ScriptTake};

fn source_missing(app: &FilmcraftApp, source: ItemId) -> bool {
    let Some(item) = app.session.project.item(source) else { return super::practice::examples(app, source).is_none() };
    match &item.kind {
        ItemKind::Media(_) | ItemKind::Subclip { .. } => app
            .session
            .project
            .resolve_media(source)
            .and_then(|(root, _, _)| app.session.project.item(root))
            .is_none_or(|item| crate::panels::project_views::media_badge(app, item).offline),
        ItemKind::Sequence(sequence) => sequence.multicam.is_none(),
        _ => true,
    }
}

pub(super) fn needs_rebind(app: &FilmcraftApp, take: &ScriptTake) -> bool {
    take.source.is_none_or(|source| source_missing(app, source))
}

/// The one available clip selected in Project, which a rebind reconnects to.
pub(super) fn selected_source(app: &FilmcraftApp) -> Option<ItemId> {
    let [source] = app.session.state.project_selection.as_slice() else { return None };
    (!source_missing(app, *source)).then_some(*source)
}

/// The rows a candle's or a thumbnail's menu offers for `take`'s source: Find in Project while it has one, and the
/// rebind to the selected Project clip, disabled with its reason until one available clip is selected.
pub(super) fn source_entries(app: &FilmcraftApp, take: &ScriptTake) -> Vec<Entry<MenuAct>> {
    let mut entries = Vec::new();
    if let Some(source) = take.source {
        entries.push(Entry::new(MenuAct::FindInProject(source), tl!("Find in Project")));
    }
    let rebind = Entry::new(MenuAct::RebindSelected(take.id.0), tl!("Rebind to Selected Project Clip"))
        .full_key(format!("script.take.{}.rebindSelected", take.id.0))
        .description(if app.ui.script.practicing {
            tl!("Reconnect matching practice candles. Changes reset when you leave Help.")
        } else {
            tl!("Reconnect every matching candle in all scripts. Matching footage keeps its marks; other replacements require review.")
        });
    entries.push(if selected_source(app).is_some() {
        rebind
    } else {
        rebind.enabled(false).disabled_reason(tl!("Select one available media clip, subclip, or multicamera source in Project first."))
    });
    entries
}
