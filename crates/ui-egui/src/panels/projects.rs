//! The desktop Projects screen and the short idle save for its current document.

use std::time::Duration;

use egui::{Align, Button, Layout, Rect, RichText, Stroke, TextEdit, Ui, UiBuilder, pos2, vec2};
use filmcraft_engine::project_library::{Entry, Listing};
use serde_json::{Value, json};

use crate::{
    FilmcraftApp,
    icons::{self, Icon},
    native_dialogs::FileDialog,
    state::Mode,
    theme::Tokens,
};

const SAVE_IDLE: f64 = 1.25;

#[derive(Default)]
pub(crate) struct Projects {
    listing: Listing,
    query: String,
    editor_epoch: u64,
    pub(crate) editor_available: bool,
    focus_new: bool,
    edit_revision: Option<(u64, f64)>,
    attempted_save: bool,
    pub(crate) save_error: Option<String>,
    pub(crate) action_error: Option<String>,
    announced_count: Option<usize>,
    save_announcement: Option<String>,
}

impl FilmcraftApp {
    /// Enter the desktop library after startup or an already-confirmed navigation.
    pub fn enter_projects(&mut self, editor_available: bool) {
        if !self.session.project_library.enabled() {
            return;
        }
        self.stop();
        self.stop_source();
        self.ui.fullscreen_program = false;
        self.ui.mode = Mode::Projects;
        self.ui.status.clear();
        self.projects.editor_epoch = self.session.document_epoch;
        self.projects.editor_available = editor_available;
        self.projects.focus_new = true;
        self.projects.action_error = None;
        self.projects.announced_count = None;
        refresh(self);
    }
}

pub(crate) fn tick(app: &mut FilmcraftApp, ctx: &egui::Context, now: f64) {
    if app.ui.mode == Mode::Projects && app.projects.editor_epoch != app.session.document_epoch {
        app.set_mode(Mode::Edit);
    }
    let s = &app.session;
    if !s.is_dirty() || !s.project_library.manages(s.path.as_deref()) {
        app.projects.edit_revision = None;
        app.projects.save_error = None;
        return;
    }
    if s.trim_play.active() || app.ui.clip_dialog.as_ref().is_some_and(|dialog| super::clip_dialogs::is_save_prompt(&dialog.command)) {
        app.projects.edit_revision = None;
        return;
    }
    if app.projects.edit_revision.is_none_or(|(revision, _)| revision != s.revision) {
        app.projects.edit_revision = Some((s.revision, now + SAVE_IDLE));
        app.projects.attempted_save = false;
    }
    let Some((_, due)) = app.projects.edit_revision else { return };
    if app.projects.attempted_save {
        return;
    }
    if now < due {
        ctx.request_repaint_after(Duration::from_secs_f64(due - now));
        return;
    }
    app.projects.attempted_save = true;
    let error = app.session.flush_library_project().err().map(|e| e.to_string());
    let message = error.as_ref().map_or_else(|| tl!("Project saved").to_string(), |error| tlf!("Could not save the project. {error}", error));
    app.projects.save_announcement = Some(message.clone());
    app.projects.save_error = error.map(|_| message);
    ctx.request_repaint();
}

pub(crate) fn announce_pending(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if let Some(message) = app.projects.save_announcement.take() {
        announce(ctx, &message);
    }
}

fn announce(ctx: &egui::Context, message: &str) {
    use craft_ui::runtime::access::{Politeness, announce};
    announce(ctx, message, Politeness::Polite);
}

pub(crate) fn refresh(app: &mut FilmcraftApp) {
    app.projects.announced_count = None;
    match app
        .session
        .execute("projects.list", json!({}))
        .map_err(|e| e.to_string())
        .and_then(|listing| serde_json::from_value::<Listing>(listing).map_err(|e| e.to_string()))
    {
        Ok(listing) => app.projects.listing = listing,
        Err(error) => app.projects.listing.error = Some(error),
    }
}

pub(crate) fn choose_folder(app: &mut FilmcraftApp) -> Result<Value, String> {
    let at = app.projects.listing.folder.clone().filter(|path| std::path::Path::new(path).is_dir());
    app.pick(FileDialog::Folder { at }, |app, paths| {
        let Some(path) = paths.into_iter().next() else { return Ok(Value::Null) };
        let result = app.session.execute("projects.setFolder", json!({"path": path})).map_err(|e| e.to_string());
        app.projects.action_error = result.as_ref().err().cloned();
        if result.is_ok() {
            refresh(app);
        }
        result
    })
}

pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect) {
    let t = app.tokens;
    ui.painter().rect_filled(rect, t.radius, t.panel_bg);
    let gutter = (rect.width() * 0.04).clamp(16.0, 40.0);
    let width = (rect.width() - 2.0 * gutter).clamp(0.0, 1160.0);
    let area = Rect::from_min_size(pos2(rect.center().x - width / 2.0, rect.top()), vec2(width, rect.height()));
    let mut content = ui.new_child(UiBuilder::new().id_salt("projects").max_rect(area).layout(egui::Layout::top_down(egui::Align::Min)));
    content.set_clip_rect(rect);
    let mut selection = None;
    egui::ScrollArea::vertical().id_salt("projects-scroll").auto_shrink([false, false]).show(&mut content, |ui| {
        toolbar(app, ui);
        let query = app.projects.query.trim().to_lowercase();
        let listing = &app.projects.listing;
        if let Some(error) = listing.error.as_deref() {
            let message = tlf!("Could not read the Projects folder. {error}", error);
            ui.label(RichText::new(&message).color(t.text));
            if app.projects.announced_count.is_none() {
                announce(ui.ctx(), &message);
            }
            if control(ui, &mut app.auto, "projects.retry", tl!("Retry"), t.text).clicked() {
                app.projects.action_error = None;
                app.projects.announced_count = None;
                selection = Some(Action::Refresh);
            }
        }
        if let Some(error) = app.projects.action_error.as_deref() {
            ui.label(RichText::new(error).color(t.text));
        }
        let library: Vec<_> = listing.projects.iter().enumerate().filter(|(_, p)| matches(p, &query)).collect();
        let recent: Vec<_> = listing.recent.iter().enumerate().filter(|(_, p)| matches(p, &query)).collect();
        let count = library.len() + recent.len();
        if app.projects.announced_count != Some(count) {
            app.projects.announced_count = Some(count);
            let message = tlf!("{count} projects", count);
            announce(ui.ctx(), &message);
        }
        if library.is_empty() && listing.error.is_none() {
            let (icon, text) = if query.is_empty() {
                (Icon::Film, tl!("No projects in this folder yet."))
            } else {
                (Icon::Search, tl!("No library projects match your search."))
            };
            empty_library(ui, icon, text, t);
        }
        if let Some(path) = cards(ui, &mut app.auto, "projects.library", &library, &listing.projects, t) {
            selection = Some(Action::Open(path));
        }
        if !recent.is_empty() {
            section_heading(ui, tl!("Recent"), t);
            if let Some(path) = cards(ui, &mut app.auto, "projects.recent", &recent, &listing.recent, t) {
                selection = Some(Action::Open(path));
            }
        }
        ui.add_space(24.0);
    });
    match selection {
        Some(Action::Open(path)) => invoke(app, ui.ctx(), "file.open", json!({"path": path})),
        Some(Action::Refresh) => refresh(app),
        None => {}
    }
}

enum Action {
    Open(String),
    Refresh,
}

fn toolbar(app: &mut FilmcraftApp, ui: &mut Ui) {
    let t = app.tokens;
    let title = RichText::new(tl!("Projects")).font(Tokens::semibold(36.0)).color(t.text);
    ui.add_space(36.0);
    if ui.available_width() >= 620.0 {
        ui.horizontal(|ui| {
            ui.heading(title);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| project_actions(app, ui));
        });
    } else {
        ui.heading(title);
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| project_actions(app, ui));
    }
    ui.add_space(18.0);
    ui.separator();
    ui.add_space(16.0);
    if ui.available_width() >= 620.0 {
        ui.horizontal(|ui| {
            library_heading(app, ui);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| search_field(app, ui));
        });
    } else {
        ui.horizontal_wrapped(|ui| library_heading(app, ui));
        search_field(app, ui);
    }
    ui.add_space(12.0);
}

fn library_heading(app: &mut FilmcraftApp, ui: &mut Ui) {
    let t = app.tokens;
    ui.heading(RichText::new(tl!("Library")).font(Tokens::semibold(19.0)).color(t.text));
    ui.add_space(8.0);
    let label = tl!("Choose Projects Folder…");
    let text = RichText::new(label).font(Tokens::ui(13.0)).color(t.text_dim);
    let mut folder = ui.add(Button::new(text).frame(false).min_size(vec2(0.0, 34.0))).on_hover_cursor(egui::CursorIcon::PointingHand);
    if let Some(path) = &app.projects.listing.folder {
        folder = folder.on_hover_text(path);
    }
    draw_focus(ui, &folder);
    app.auto.add_response("projects.folder", &folder, label);
    if folder.clicked() {
        invoke(app, ui.ctx(), "app.projects.chooseFolder", json!({}));
    }
}

fn search_field(app: &mut FilmcraftApp, ui: &mut Ui) {
    let label = tl!("Search projects");
    let response = ui
        .scope(|ui| {
            ui.visuals_mut().weak_text_color = Some(app.tokens.text_dim);
            ui.visuals_mut().selection.stroke.color = app.tokens.text;
            ui.add(
                TextEdit::singleline(&mut app.projects.query)
                    .hint_text(label)
                    .font(Tokens::ui(14.0))
                    .desired_width(268.0_f32.min(ui.available_width()))
                    .margin(egui::Margin { left: 32, right: 10, top: 9, bottom: 9 }),
            )
        })
        .inner;
    let rect = Rect::from_center_size(pos2(response.rect.left() + 16.0, response.rect.center().y), vec2(14.0, 14.0));
    icons::paint(ui.painter(), rect, Icon::Search, app.tokens.text_dim);
    app.auto.add_response("projects.search", &response, label);
}

fn project_actions(app: &mut FilmcraftApp, ui: &mut Ui) {
    let t = app.tokens;
    let new = ui
        .scope(|ui| {
            let widgets = &mut ui.visuals_mut().widgets;
            for (visual, color) in [(&mut widgets.inactive, t.text), (&mut widgets.hovered, t.text_dim), (&mut widgets.active, t.text_dim)] {
                visual.bg_fill = color;
                visual.weak_bg_fill = color;
                visual.bg_stroke = Stroke::NONE;
            }
            control(ui, &mut app.auto, "projects.new", tl!("New Project"), t.panel_bg)
        })
        .inner;
    if std::mem::take(&mut app.projects.focus_new) {
        new.request_focus();
    }
    if new.clicked() {
        invoke(app, ui.ctx(), "projects.new", json!({"name": tl!("Untitled Project")}));
    }
    if control(ui, &mut app.auto, "projects.open", tl!("Open Project…"), t.text).clicked() {
        invoke(app, ui.ctx(), "file.open", json!({}));
    }
}

fn section_heading(ui: &mut Ui, label: &str, t: Tokens) {
    ui.add_space(24.0);
    ui.heading(RichText::new(label).font(Tokens::semibold(18.0)).color(t.text));
    ui.add_space(8.0);
}

fn empty_library(ui: &mut Ui, icon: Icon, text: &str, t: Tokens) {
    egui::Frame::new().fill(t.control_surface).corner_radius(8).inner_margin(20).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.vertical_centered(|ui| {
            ui.add_space(12.0);
            let (symbol, _) = ui.allocate_exact_size(vec2(28.0, 28.0), egui::Sense::hover());
            icons::paint(ui.painter(), symbol, icon, t.text_dim);
            ui.add_space(8.0);
            ui.label(RichText::new(text).font(Tokens::ui(14.0)).color(t.text_dim));
            ui.add_space(12.0);
        });
    });
}

fn invoke(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: Value) {
    app.projects.action_error = crate::menus::invoke(app, ctx, id, params).err();
    if let Some(error) = &app.projects.action_error {
        announce(ctx, error);
    }
}

fn matches(entry: &Entry, query: &str) -> bool {
    query.is_empty() || entry.name.to_lowercase().contains(query) || entry.folder.to_lowercase().contains(query)
}

fn control(ui: &mut Ui, auto: &mut crate::automation::Registry, id: &str, label: &str, color: egui::Color32) -> egui::Response {
    let text = RichText::new(label).font(Tokens::semibold(13.0)).color(color);
    let response = ui
        .push_id(id, |ui| {
            ui.spacing_mut().button_padding.x = 14.0;
            ui.add(Button::new(text).min_size(vec2(0.0, 34.0)).corner_radius(6.0))
        })
        .inner
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    draw_focus(ui, &response);
    auto.add_response(id, &response, label);
    response
}

fn draw_focus(ui: &Ui, response: &egui::Response) {
    if response.has_focus() {
        ui.painter().rect_stroke(response.rect.expand(2.0), 8, Stroke::new(1.5, ui.visuals().text_color()), egui::StrokeKind::Outside);
    }
}

fn cards(ui: &mut Ui, auto: &mut crate::automation::Registry, prefix: &str, entries: &[(usize, &Entry)], all: &[Entry], t: Tokens) -> Option<String> {
    let mut name_counts = std::collections::HashMap::new();
    for entry in all {
        *name_counts.entry(entry.name.to_lowercase()).or_insert(0_usize) += 1;
    }
    let available = ui.available_width();
    let columns = if available >= 930.0 {
        3
    } else if available >= 560.0 {
        2
    } else {
        1
    };
    let gap = 14.0;
    let width = ((available - gap * (columns - 1) as f32) / columns as f32).max(1.0);
    let mut open = None;
    for row in entries.chunks(columns) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (index, entry) in row {
                let folder = (name_counts.get(&entry.name.to_lowercase()).copied().unwrap_or_default() > 1).then_some(if entry.folder.is_empty() {
                    tl!("Library folder")
                } else {
                    &entry.folder
                });
                if card(ui, auto, &format!("{prefix}.{index}"), entry, folder, t, width).clicked() {
                    open = Some(entry.path.clone());
                }
            }
        });
        ui.add_space(8.0);
    }
    open
}

fn card(ui: &mut Ui, auto: &mut crate::automation::Registry, id: &str, entry: &Entry, folder: Option<&str>, t: Tokens, width: f32) -> egui::Response {
    let date = entry
        .modified
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|time| filmcraft_engine::media_browser::format_date(time.as_secs()));
    let modified = date.as_ref().map_or_else(|| tl!("Modified time unavailable").to_string(), |date| tlf!("Modified {date} UTC", date));
    let short_date = date.as_deref().and_then(|date| date.split_once(' ')).map_or(modified.as_str(), |(day, _)| day);
    let (rect, response) = ui.push_id(&entry.path, |ui| ui.allocate_exact_size(vec2(width, 92.0), egui::Sense::click())).inner;
    let response = response.on_hover_text(&entry.path).on_hover_cursor(egui::CursorIcon::PointingHand);
    let label = match folder {
        Some(folder) => format!("{}, {folder}, {modified}", entry.name),
        None => format!("{}, {modified}", entry.name),
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, response.enabled(), &label));
    let fill = if response.hovered() { t.hover } else { t.control_surface };
    let border = if response.has_focus() { Stroke::new(1.5, t.text) } else { Stroke::new(1.0, t.separator) };
    let painter = ui.painter();
    painter.rect(rect, 8, fill, border, egui::StrokeKind::Inside);
    let icon = Rect::from_center_size(pos2(rect.left() + 38.0, rect.center().y), vec2(46.0, 46.0));
    painter.rect_filled(icon, 6, t.control_well);
    icons::paint(painter, icon.shrink(11.0), Icon::Film, t.text_dim);
    if response.hovered() || response.has_focus() {
        let hint = Rect::from_center_size(pos2(rect.right() - 17.0, rect.center().y), vec2(12.0, 12.0));
        icons::paint(painter, hint, Icon::ChevronRight, t.text_dim);
    }
    let top = if folder.is_some() { 16.0 } else { 25.0 };
    let text_rows = [
        (Some(entry.name.as_str()), Tokens::semibold(16.0), t.text, top),
        (folder, Tokens::ui(12.0), t.text_dim, 39.0),
        (Some(short_date), Tokens::ui(13.0), t.text_dim, if folder.is_some() { 57.0 } else { 49.0 }),
    ];
    for (line, font, color, y) in text_rows {
        let Some(line) = line else { continue };
        let mut job = egui::text::LayoutJob::simple_singleline(line.to_string(), font, color);
        job.wrap.max_width = (width - 105.0).max(1.0);
        job.wrap.max_rows = 1;
        painter.galley(rect.min + vec2(74.0, y), painter.layout_job(job), color);
    }
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
    auto.add_response(id, &response, &entry.name);
    response
}
