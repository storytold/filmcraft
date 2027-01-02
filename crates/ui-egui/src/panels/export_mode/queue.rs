use super::{CUSTOM, FilmcraftApp, Value, json};
use craft::behavior::{DisplayOrder, EditEvent, IconId, ItemSource, Mixed, Selection};
use craft::theme::TypeRole;
use craft::timeline::ui::{RenderItemId, RenderQueueEvent, RenderQueueItem, RenderQueueList, RenderStatus};
use craft::ui::contract::{Bind, Props as _, RowAlign, SelectMode, Show as _, ShowCollection as _, ShowContainer as _};
use craft::ui::display::{Icon, Text};
use craft::ui::layout_components::Row;
use craft::ui::list::{List, ListRow};
use craft::ui::primitives::IconSpec;

struct Destination;
impl DisplayOrder<u8> for Destination {
    fn len(&self) -> usize {
        1
    }
    fn key(&self, _: usize) -> u8 {
        0
    }
}
impl ItemSource<u8> for Destination {}

pub(super) fn queue_column(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    // what is exported heads the sidebar: the sequence, with the glyph the project list gives a sequence
    if let Some(name) = app.session.state.active_sequence.and_then(|seq| app.session.project.item(seq)).map(|item| item.name.clone()) {
        Text::new(tl!("Source")).role(TypeRole::BodyStrong).show(ui);
        Row::new().align(RowAlign::Center).show(ui, |ui, _| {
            Icon::new(IconSpec::svg(IconId::new("sequence"))).show(ui);
            Text::new(name.clone()).automation_key("export.source").show(ui);
        });
        let gap = craft::ui::runtime::env::Env::of(ui).tokens.tokens().space.gap.row;
        ui.add_space(gap);
    }
    Text::new(tl!("Destinations")).role(TypeRole::BodyStrong).show(ui);
    let mut selected = Selection::single(0u8);
    List::new(tl!("Destinations"))
        .natural_height(true)
        .select(SelectMode::Single)
        .selection(Bind::bound(&mut selected))
        .automation_key("export.destination")
        .show_items(ui, &Destination, &mut |_, _| {
            ListRow::new(tl!("Media File")).icon(IconSpec::svg(IconId::new("import"))).automation_key("export.destination.mediaFile")
        });

    let values: Vec<Value> = app.session.execute("export.queue.list", json!({})).ok().and_then(|v| v["items"].as_array().cloned()).unwrap_or_default();
    let now = app.now();
    let items: Vec<_> = values
        .iter()
        .map(|it| {
            let id = it["id"].as_u64().unwrap_or(0);
            let reached = it["job"].as_u64().and(it["progress"].as_f64()).map(|fraction| fraction as f32);
            let status = match it["status"].as_str().unwrap_or("") {
                "ready" => RenderStatus::Ready,
                "encoding" => {
                    let remaining = app.steady_texts.sample::<Option<std::time::Duration>>(&format!("queue.{id}"), now, || {
                        it["etaSeconds"].as_f64().and_then(|s| std::time::Duration::try_from_secs_f64(s).ok())
                    });
                    RenderStatus::encoding(it["progress"].as_f64().unwrap_or(0.0) as f32, remaining)
                }
                "done" => RenderStatus::Done,
                // An item that ran keeps the share it reached; one cancelled before it ran has none.
                "failed" => RenderStatus::failed(it["error"].as_str().unwrap_or(""), reached),
                _ => RenderStatus::cancelled(reached),
            };
            let file = std::path::Path::new(it["path"].as_str().unwrap_or("")).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            let preset = it["preset"].as_str().filter(|s| !s.is_empty()).unwrap_or(CUSTOM);
            RenderQueueItem::new(RenderItemId::new(id), it["sequenceName"].as_str().unwrap_or(""), file, crate::i18n::t(preset), status)
        })
        .collect();
    let n = items.len();
    let label = tlf!("Queue ({n})", n);
    Text::new(label.clone()).role(TypeRole::BodyStrong).show(ui);
    let events = RenderQueueList::new(label, &items, Bind::bound(&mut app.ui.export.queue_selection))
        .running(app.session.export_queue.running)
        .automation_key("export.queue")
        .show(ui)
        .events;
    // RenderItemId is opaque; map the reported key back to the engine id in the same snapshot.
    let id_of = |key| items.iter().position(|item| item.id == key).and_then(|i| values[i]["id"].as_u64());
    // Events belong to this pass only; a second pass receives no first-pass input.
    for event in events {
        let action = match event {
            RenderQueueEvent::Reorder(
                EditEvent::Set { before: Mixed::Same(before), after, .. } | EditEvent::Commit { before: Mixed::Same(before), after, .. },
            ) => id_of(after.key).map(|id| ("export.queue.move", json!({"id": id, "by": after.to as i64 - before.to as i64}))),
            RenderQueueEvent::Cancel(key) => id_of(key).map(|id| ("export.queue.cancel", json!({"id": id}))),
            RenderQueueEvent::Retry(key) => id_of(key).map(|id| ("export.queue.retry", json!({"id": id, "start": true}))),
            RenderQueueEvent::Remove(key) => id_of(key).map(|id| ("export.queue.remove", json!({"id": id}))),
            RenderQueueEvent::Start => Some(("export.queue.start", json!({}))),
            RenderQueueEvent::Stop => Some(("export.queue.stop", json!({}))),
            RenderQueueEvent::ClearFinished => Some(("export.queue.clear", json!({}))),
            _ => None,
        };
        if let Some((command, params)) = action
            && let Err(e) = app.session.execute(command, params)
        {
            app.ui.status = e.to_string();
        }
    }
}
