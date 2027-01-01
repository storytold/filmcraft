//! Event log and background job panels.

use craft::behavior::Selection;
use craft::timeline::ui::{RenderItemId, RenderQueueEvent, RenderQueueList, RenderQueueStyle};
use craft::ui::contract::Bind;
use craft::ui::list::{EventLogState, LogEvent};
use craft::ui::patterns::panels::EventsPanel;
use craft::ui::runtime::env::{AgeStyle, Env};
use egui::Rect;
use serde_json::json;

use crate::FilmcraftApp;

/// Shows the session log and its filter.
pub fn events(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let entries: Vec<_> = app
        .session
        .log
        .entries
        .iter()
        .map(|entry| {
            LogEvent::new(entry.id, super::panel_state::list_level(entry.level), entry.source.clone(), entry.message.clone(), entry.time_ms).count(entry.count)
        })
        .collect();
    let mut state = EventLogState::default();
    state.min_level = super::panel_state::event_level(&app.ui.panels.events.level);
    let mut selection = app.ui.panels.events.selected.map_or_else(Selection::default, Selection::single);
    let now = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let mut child = super::padded_body(ui, rect);
    let env = Env::of(&child);
    let out = EventsPanel::new(tl!("Events"), &entries, Bind::bound(&mut state), Bind::bound(&mut selection), move |time| {
        env.relative_age(now.saturating_sub(time) / 1000, AgeStyle::Short)
    })
    .automation_key("events")
    .show(&mut child);
    if out.level.as_ref().is_some_and(|edit| !edit.events.is_empty()) {
        app.ui.panels.events.level = super::panel_state::event_level_name(state.min_level);
    }
    app.ui.panels.events.selected = selection.lead;
    if out.cleared {
        app.ui.panels.events.selected = None;
        if let Err(error) = app.session.execute("events.clear", json!({})) {
            app.ui.status = error.to_string();
        }
    }
}

/// Shows background jobs and dispatches cancellations.
pub fn progress(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let mut child = super::padded_body(ui, rect);
    job_list(app, &mut child, "progress");
}

/// The jobs as a list with their progress, each running one with Cancel: the Progress panel's, and the header's
/// Progress popover's, keyed `key`.
pub(crate) fn job_list(app: &mut FilmcraftApp, ui: &mut egui::Ui, key: &str) {
    let views = crate::jobs::job_views(app);
    let items = crate::jobs::render_items(&views);
    let mut selection = Selection::default();
    let mut finished = app.ui.panels.progress.show_finished;
    let out = RenderQueueList::new(tl!("Progress"), &items, Bind::bound(&mut selection))
        .style(RenderQueueStyle::Jobs)
        .show_finished(Bind::bound(&mut finished))
        .automation_key(key)
        .show(ui);
    app.ui.panels.progress.show_finished = finished;
    for event in out.events {
        if let RenderQueueEvent::Cancel(id) = event
            && let Some(job) = views.iter().find(|job| RenderItemId::new(job.id) == id)
            && let Err(error) = app.session.execute("jobs.cancel", json!({"job": job.id}))
        {
            app.ui.status = error.to_string();
        }
    }
}
