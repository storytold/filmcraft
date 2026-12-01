//! Open document views. The internal Help tab has no Project item ID.
use super::{FilmcraftApp, ItemId, Rect, ScriptUi, practice};
use crate::dock::{DocumentTab, document_tab_drag};
use egui::{Key, Sense, vec2};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct ScriptTab {
    pub(super) item: Option<u64>,
    pub(super) selected_lines: Option<(u64, u64)>,
    pub(super) take_scroll: f32,
}

impl ScriptUi {
    pub(super) fn ensure_tab(&mut self, item: Option<u64>) {
        if !self.tabs.iter().any(|tab| tab.item == item) {
            self.tabs.push(ScriptTab { item, ..Default::default() });
        }
    }
}

pub(crate) fn activate(app: &mut FilmcraftApp, item: Option<u64>) {
    if item.is_some() {
        app.ui.script.open_document(item);
    } else if !app.ui.script.practicing {
        practice::open(app);
    }
    remember_tabs(app);
}

fn remember_tabs(app: &mut FilmcraftApp) {
    let state = &app.ui.script;
    let view = &mut app.session.state.script_tabs;
    view.open.clear();
    view.open.extend(state.tabs.iter().map(|tab| tab.item.map(ItemId)));
    view.active = state.item.map(ItemId);
}

pub(super) fn reconcile(app: &mut FilmcraftApp) {
    let project = &app.session.project;
    let exists = |id| project.item(ItemId(id)).is_some_and(|item| item.as_script().is_some());
    let state = &mut app.ui.script;
    let previous_count = state.tabs.len();
    state.tabs.retain(|tab| tab.item.is_none_or(exists));
    if state.item.is_some_and(exists) {
        // Older saved views only have the active item's ID.
        state.ensure_tab(state.item);
        if state.tabs.len() != previous_count {
            remember_tabs(app);
        }
    } else if !state.practicing {
        let next = if state.item.is_none() && state.tabs.iter().any(|tab| tab.item.is_none()) { None } else { state.tabs.last().and_then(|tab| tab.item) };
        activate(app, next);
    } else if state.tabs.len() != previous_count {
        remember_tabs(app);
    }
}

fn close(app: &mut FilmcraftApp, item: Option<u64>) {
    let state = &mut app.ui.script;
    let Some(index) = state.tabs.iter().position(|tab| tab.item == item) else { return };
    state.tabs.remove(index);
    if state.item == item {
        let next = state.tabs.get(index).or_else(|| state.tabs.last()).and_then(|tab| tab.item);
        activate(app, next);
    }
}

pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, strip: Rect) {
    let t = app.tokens;
    let active = app.ui.script.item;
    let can_close_help = app.ui.script.tabs.len() > 1;
    let mut switch = None;
    let mut closing = None;
    let mut reorder = None;
    let title = tl!("Open scripts");
    let mut strip_ui =
        ui.new_child(egui::UiBuilder::new().id_salt("script.tabs").max_rect(strip).accessibility_role(egui::Role::TabList).accessibility_label(title));
    app.auto.add("script.tabs", strip, title);
    let selection_id = strip_ui.scope_id().with("active");
    let selection = (active, app.ui.script.tabs.iter().position(|tab| tab.item == active));
    let changed = strip_ui.data_mut(|data| {
        let previous = data.get_temp(selection_id);
        data.insert_temp(selection_id, selection);
        previous != Some(selection)
    });
    strip_ui.painter().rect_filled(strip, 0.0, t.tab_bg);
    egui::ScrollArea::horizontal().id_salt("open").animated(false).max_height(strip.height()).auto_shrink([false, false]).show(&mut strip_ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(DocumentTab::STRIP_INSET);
            let mut tab_responses = Vec::with_capacity(app.ui.script.tabs.len());
            for (index, tab) in app.ui.script.tabs.iter().enumerate() {
                let item = tab.item;
                let name = item.and_then(|id| app.session.project.item(ItemId(id))).map_or(tl!("Help"), |it| it.name.as_str());
                let key = item.map_or_else(|| "help".into(), |id| id.to_string());
                let selected = item == active;
                let closable = item.is_some() || can_close_help;
                let tab = DocumentTab::new(ui.painter(), name, selected, closable);
                let width = tab.width().min(strip.width().clamp(40.0, 240.0));
                let truncated = tab.width() > width;
                let (_, rect) = ui.allocate_space(vec2(width, strip.height()));
                let response = ui.interact(rect, egui::Id::unique(("script.tab", item)), Sense::click_and_drag());
                app.auto.add_response(&format!("script.tab.{key}"), &response, name);
                let painter = ui.painter().clone();
                if let Some(close) = tab.show(ui, &painter, &response, response.id.with("close"), &t) {
                    let label = tlf!("Close {name}", name = name);
                    close.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, close.enabled(), &label));
                    app.auto.add_response(&format!("script.tab.{key}.close"), &close, &label);
                    if close.clicked() {
                        closing = Some(item);
                    }
                    close.on_hover_text(label);
                }
                if closable && response.middle_clicked() {
                    closing = Some(item);
                }
                if response.dragged_by(egui::PointerButton::Primary)
                    && let Some(pos) = response.interact_pointer_pos()
                    && strip.y_range().contains(pos.y)
                {
                    // Reveal neighbours past the edge of the horizontal scroll area.
                    let edge = ui.spacing().interact_size.y.min(strip.width() / 2.0);
                    let speed = (strip.left() + edge - pos.x).clamp(0.0, edge) - (pos.x - strip.right() + edge).clamp(0.0, edge);
                    if speed != 0.0 {
                        ui.scroll_with_delta(vec2(speed * 12.0 * ui.input(|i| i.stable_dt.min(0.1)), 0.0));
                    }
                }
                if response.clicked() || response.drag_started_by(egui::PointerButton::Primary) {
                    switch = Some(item);
                }
                if response.has_focus() {
                    ui.memory_mut(|m| m.set_focus_lock_filter(response.id, egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
                    let shift = ui.input(|i| i.modifiers.shift);
                    let modifiers = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
                    let next = ui.input_mut(|i| {
                        if i.consume_key(modifiers, Key::ArrowRight) {
                            Some(index + 1)
                        } else if i.consume_key(modifiers, Key::ArrowLeft) {
                            index.checked_sub(1)
                        } else {
                            None
                        }
                    });
                    if let Some(next) = next.filter(|&next| next < app.ui.script.tabs.len()) {
                        if shift {
                            reorder = Some((index, next));
                            switch = Some(item);
                        } else {
                            switch = Some(app.ui.script.tabs[next].item);
                        }
                    }
                }
                if truncated {
                    response.clone().on_hover_text(name);
                }
                if selected && changed {
                    ui.scroll_to_rect(rect, None);
                }
                tab_responses.push(response);
                ui.add_space(DocumentTab::GAP);
            }
            reorder = reorder.or_else(|| document_tab_drag(&tab_responses, 0));
        });
    });
    if (closing == Some(active) || switch.is_some_and(|item| item != active)) && !super::finish_script_fields(app) {
        return;
    }
    if let Some((from, to)) = reorder {
        let tabs = &mut app.ui.script.tabs;
        let tab = tabs.remove(from);
        tabs.insert(to.min(tabs.len()), tab);
        remember_tabs(app);
        ui.ctx().request_repaint();
    }
    if let Some(item) = closing {
        close(app, item);
        switch = Some(app.ui.script.item);
    }
    if let Some(item) = switch {
        activate(app, item);
        ui.memory_mut(|m| {
            m.move_focus(egui::FocusDirection::None);
            m.request_focus(egui::Id::unique(("script.tab", item)));
        });
    }
}
