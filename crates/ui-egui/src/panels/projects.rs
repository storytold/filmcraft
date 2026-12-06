//! The desktop Projects screen and the short idle save for its current document.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, SystemTime};

use egui::{Align, Button, Color32, CornerRadius, Layout, Rect, RichText, Sense, Stroke, TextEdit, Ui, UiBuilder, pos2, vec2};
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
const SUBBAR_H: f32 = 40.0;
const SEARCHBAR_H: f32 = 44.0;
const FOOTER_H: f32 = 58.0;
const SIDEBAR_W: f32 = 220.0;
const THUMB_MIN: f32 = 150.0;
const THUMB_MAX: f32 = 340.0;
const THUMB_DEFAULT: f32 = 220.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ViewMode {
    #[default]
    Grid,
    List,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SortBy {
    #[default]
    DateModified,
    Name,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FilterBy {
    #[default]
    Name,
    Folder,
    All,
}

impl FilterBy {
    fn label(self) -> &'static str {
        match self {
            Self::Name => tl!("Name"),
            Self::Folder => tl!("Folder"),
            Self::All => tl!("All"),
        }
    }
}

struct CachedThumb {
    modified: Option<SystemTime>,
    texture: Option<egui::TextureHandle>,
}

pub(crate) struct Projects {
    listing: Listing,
    query: String,
    search_open: bool,
    focus_search: bool,
    filter_by: FilterBy,
    view: ViewMode,
    show_info: bool,
    thumb_width: f32,
    sort_by: SortBy,
    sort_desc: bool,
    sidebar_open: bool,
    current_folder: String,
    new_folder_draft: Option<String>,
    focus_new_folder: bool,
    rename_draft: Option<(String, String)>,
    focus_rename: bool,
    thumbs: HashMap<String, CachedThumb>,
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

impl Default for Projects {
    fn default() -> Self {
        Self {
            listing: Listing::default(),
            query: String::new(),
            search_open: false,
            focus_search: false,
            filter_by: FilterBy::Name,
            view: ViewMode::Grid,
            show_info: false,
            thumb_width: THUMB_DEFAULT,
            sort_by: SortBy::DateModified,
            sort_desc: true,
            sidebar_open: false,
            current_folder: String::new(),
            new_folder_draft: None,
            focus_new_folder: false,
            rename_draft: None,
            focus_rename: false,
            thumbs: HashMap::new(),
            editor_epoch: 0,
            editor_available: false,
            focus_new: false,
            edit_revision: None,
            attempted_save: false,
            save_error: None,
            action_error: None,
            announced_count: None,
            save_announcement: None,
        }
    }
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
        Ok(listing) => {
            if !app.projects.current_folder.is_empty() && !listing.folders.iter().any(|f| f == &app.projects.current_folder) {
                app.projects.current_folder.clear();
            }
            app.projects.listing = listing;
        }
        Err(error) => app.projects.listing.error = Some(error),
    }
}

pub(crate) fn choose_folder(app: &mut FilmcraftApp) -> Result<Value, String> {
    let at = app.projects.listing.folder.clone().filter(|path| Path::new(path).is_dir());
    app.pick(FileDialog::Folder { at }, |app, paths| {
        let Some(path) = paths.into_iter().next() else { return Ok(Value::Null) };
        let result = app.session.execute("projects.setFolder", json!({"path": path})).map_err(|e| e.to_string());
        app.projects.action_error = result.as_ref().err().cloned();
        if result.is_ok() {
            app.projects.current_folder.clear();
            refresh(app);
        }
        result
    })
}

pub(crate) fn import_project_dialog(app: &mut FilmcraftApp) -> Result<Value, String> {
    let folder = (!app.projects.current_folder.is_empty()).then(|| app.projects.current_folder.clone());
    app.pick(FileDialog::OpenProject, move |app, paths| {
        let Some(path) = paths.into_iter().next() else { return Ok(Value::Null) };
        let mut params = json!({"path": path});
        if let Some(folder) = &folder {
            params["folder"] = json!(folder);
        }
        let result = app.session.execute("projects.import", params).map_err(|e| e.to_string());
        app.projects.action_error = result.as_ref().err().cloned();
        if result.is_ok() {
            refresh(app);
            app.ui.status = tl!("Project imported").into();
        }
        result
    })
}

pub(crate) fn export_project_dialog(app: &mut FilmcraftApp, source_path: Option<String>) -> Result<Value, String> {
    let source = source_path.or_else(|| app.session.path.clone());
    let Some(source) = source else {
        return Err(tl!("Choose a project to export.").into());
    };
    let stem = Path::new(&source).file_stem().and_then(|s| s.to_str()).unwrap_or("Project");
    let suggested = format!("{stem}.{}", filmcraft_engine::PROJECT_EXTENSION);
    app.pick(FileDialog::SaveProject { name: suggested }, move |app, paths| {
        let Some(dest) = paths.into_iter().next() else { return Ok(Value::Null) };
        let result = app.session.execute("projects.export", json!({"path": source, "destination": dest})).map_err(|e| e.to_string());
        app.projects.action_error = result.as_ref().err().cloned();
        if result.is_ok() {
            app.ui.status = tlf!("Exported {path}", path = dest);
        }
        result
    })
}

enum Action {
    NewProject,
    OpenProject(String),
    OpenFolder(String),
    ExportProject(String),
    ImportProject,
    ChooseFolder,
    PromptNewFolder,
    PromptRename(String, String),
    Refresh,
}

pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect) {
    let t = app.tokens;
    ui.painter().rect_filled(rect, 0.0, t.panel_bg);

    let subbar_rect = Rect::from_min_size(rect.min, vec2(rect.width(), SUBBAR_H));
    let mut action = subbar(app, ui, subbar_rect, t);

    let mut body_top = subbar_rect.max.y;
    if app.projects.search_open {
        let search_rect = Rect::from_min_size(pos2(rect.min.x, body_top), vec2(rect.width(), SEARCHBAR_H));
        search_bar(app, ui, search_rect, t);
        body_top = search_rect.max.y;
    }

    let footer_rect = Rect::from_min_max(pos2(rect.min.x, (rect.max.y - FOOTER_H).max(body_top)), rect.max);
    let mid_rect = Rect::from_min_max(pos2(rect.min.x, body_top), pos2(rect.max.x, footer_rect.min.y));

    let content_rect = if app.projects.sidebar_open && mid_rect.width() > SIDEBAR_W + 240.0 {
        let sb_rect = Rect::from_min_size(mid_rect.min, vec2(SIDEBAR_W, mid_rect.height()));
        if let Some(a) = sidebar(app, ui, sb_rect, t) {
            action = Some(a);
        }
        ui.painter().line_segment([pos2(sb_rect.max.x, mid_rect.min.y), pos2(sb_rect.max.x, mid_rect.max.y)], Stroke::new(1.0, t.separator));
        Rect::from_min_max(pos2(sb_rect.max.x + 1.0, mid_rect.min.y), mid_rect.max)
    } else {
        mid_rect
    };

    if let Some(a) = main_canvas(app, ui, content_rect, t) {
        action = Some(a);
    }

    if let Some(a) = footer_bar(app, ui, footer_rect, t) {
        action = Some(a);
    }

    if let Some(a) = dialogs(app, ui.ctx()) {
        action = Some(a);
    }

    let ctx = ui.ctx().clone();
    match action {
        Some(Action::NewProject) => {
            let params = if app.projects.current_folder.is_empty() { json!({}) } else { json!({"folder": app.projects.current_folder}) };
            invoke(app, &ctx, "projects.new", params);
        }
        Some(Action::OpenProject(path)) => invoke(app, &ctx, "file.open", json!({"path": path})),
        Some(Action::OpenFolder(folder)) => {
            app.projects.current_folder = folder;
        }
        Some(Action::ExportProject(path)) => invoke(app, &ctx, "app.projects.export", json!({"path": path})),
        Some(Action::ImportProject) => invoke(app, &ctx, "app.projects.import", json!({})),
        Some(Action::ChooseFolder) => invoke(app, &ctx, "app.projects.chooseFolder", json!({})),
        Some(Action::PromptNewFolder) => {
            app.projects.new_folder_draft = Some(String::new());
            app.projects.focus_new_folder = true;
        }
        Some(Action::PromptRename(path, current)) => {
            app.projects.rename_draft = Some((path, current));
            app.projects.focus_rename = true;
        }
        Some(Action::Refresh) => refresh(app),
        None => {}
    }
}

fn subbar(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect, t: Tokens) -> Option<Action> {
    let mut action = None;
    ui.painter().rect_filled(rect, 0.0, t.header_bg);
    ui.painter().line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, t.separator));

    let inner = rect.shrink2(vec2(14.0, 0.0));
    let mut row = ui.new_child(UiBuilder::new().id_salt("projects-subbar").max_rect(inner).layout(Layout::left_to_right(Align::Center)));
    row.spacing_mut().item_spacing.x = 6.0;

    // Left cluster: sidebar toggle + Projects breadcrumb
    let sb = toolbar_icon(&mut row, &mut app.auto, "projects.sidebarToggle", Icon::Sidebar, app.projects.sidebar_open, t, tl!("Toggle sidebar"));
    if sb.clicked() {
        app.projects.sidebar_open = !app.projects.sidebar_open;
    }

    if app.projects.current_folder.is_empty() {
        row.label(RichText::new(tl!("Projects")).font(Tokens::semibold(13.5)).color(t.text));
    } else {
        let root_btn = row
            .add(Button::new(RichText::new(tl!("Projects")).font(Tokens::semibold(13.5)).color(t.text_dim)).frame(false))
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        app.auto.add_response("projects.breadcrumb.root", &root_btn, tl!("Projects"));
        if root_btn.clicked() {
            action = Some(Action::OpenFolder(String::new()));
        }
        row.label(RichText::new("›").font(Tokens::ui(13.0)).color(t.text_faint));
        row.label(RichText::new(&app.projects.current_folder).font(Tokens::semibold(13.5)).color(t.text));
    }

    // Right cluster (right-to-left so visual left-to-right order matches the design):
    // [New Folder] [Choose Folder] [---Size Slider---] [Sort] [Info] [Grid] [List] [Search]
    row.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 6.0;

        let search_btn = toolbar_icon(ui, &mut app.auto, "projects.searchToggle", Icon::Search, app.projects.search_open, t, tl!("Search projects"));
        if search_btn.clicked() {
            app.projects.search_open = !app.projects.search_open;
            if app.projects.search_open {
                app.projects.focus_search = true;
            } else {
                app.projects.query.clear();
            }
        }

        let list_btn = toolbar_icon(ui, &mut app.auto, "projects.view.list", Icon::ListView, app.projects.view == ViewMode::List, t, tl!("List view"));
        if list_btn.clicked() {
            app.projects.view = ViewMode::List;
        }

        let grid_btn = toolbar_icon(ui, &mut app.auto, "projects.view.grid", Icon::Grid, app.projects.view == ViewMode::Grid, t, tl!("Gallery view"));
        if grid_btn.clicked() {
            app.projects.view = ViewMode::Grid;
        }

        let info_btn = toolbar_icon(ui, &mut app.auto, "projects.info", Icon::Info, app.projects.show_info, t, tl!("Show project info"));
        if info_btn.clicked() {
            app.projects.show_info = !app.projects.show_info;
        }

        let sort_btn = toolbar_icon(ui, &mut app.auto, "projects.sort", Icon::SortOrder, false, t, tl!("Sort projects"));
        let sort_popup = egui::Id::unique("projects-sort-popup");
        if sort_btn.clicked() {
            let open = ui.ctx().data(|d| d.get_temp::<bool>(sort_popup).unwrap_or(false));
            ui.ctx().data_mut(|d| d.insert_temp(sort_popup, !open));
        }
        if ui.ctx().data(|d| d.get_temp::<bool>(sort_popup).unwrap_or(false)) {
            let anchor = pos2(sort_btn.rect.right() - 170.0, rect.max.y + 4.0);
            let area = egui::Area::new(sort_popup.with("area")).order(egui::Order::Foreground).fixed_pos(anchor).show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(170.0);
                    ui.with_layout(Layout::top_down_justified(Align::Min), |ui| {
                        let by_date = ui.selectable_label(app.projects.sort_by == SortBy::DateModified, tl!("Date Modified"));
                        app.auto.add_response("projects.sort.dateModified", &by_date, tl!("Date Modified"));
                        if by_date.clicked() {
                            app.projects.sort_by = SortBy::DateModified;
                            ui.ctx().data_mut(|d| d.insert_temp(sort_popup, false));
                        }
                        let by_name = ui.selectable_label(app.projects.sort_by == SortBy::Name, tl!("Name"));
                        app.auto.add_response("projects.sort.name", &by_name, tl!("Name"));
                        if by_name.clicked() {
                            app.projects.sort_by = SortBy::Name;
                            ui.ctx().data_mut(|d| d.insert_temp(sort_popup, false));
                        }
                        ui.separator();
                        let desc = ui.selectable_label(app.projects.sort_desc, tl!("Descending"));
                        app.auto.add_response("projects.sort.descending", &desc, tl!("Descending"));
                        if desc.clicked() {
                            app.projects.sort_desc = true;
                            ui.ctx().data_mut(|d| d.insert_temp(sort_popup, false));
                        }
                        let asc = ui.selectable_label(!app.projects.sort_desc, tl!("Ascending"));
                        app.auto.add_response("projects.sort.ascending", &asc, tl!("Ascending"));
                        if asc.clicked() {
                            app.projects.sort_desc = false;
                            ui.ctx().data_mut(|d| d.insert_temp(sort_popup, false));
                        }
                    });
                });
            });
            if area.response.clicked_elsewhere() && !sort_btn.clicked() {
                ui.ctx().data_mut(|d| d.insert_temp(sort_popup, false));
            }
        }

        ui.add_space(6.0);
        thumb_size_slider(ui, &mut app.auto, &mut app.projects.thumb_width, app.projects.view == ViewMode::Grid, t);
        ui.add_space(6.0);

        let folder_tip = app
            .projects
            .listing
            .folder
            .as_deref()
            .map_or_else(|| tl!("Choose Projects Folder…").to_string(), |path| format!("{}\n{path}", tl!("Choose Projects Folder…")));
        let folder_btn = toolbar_icon(ui, &mut app.auto, "projects.folder", Icon::Folder, false, t, &folder_tip);
        if folder_btn.clicked() {
            action = Some(Action::ChooseFolder);
        }

        let new_folder_btn = toolbar_icon(ui, &mut app.auto, "projects.newFolder", Icon::FolderPlus, false, t, tl!("New Folder…"));
        if new_folder_btn.clicked() {
            action = Some(Action::PromptNewFolder);
        }
    });

    action
}

fn thumb_size_slider(ui: &mut Ui, auto: &mut crate::automation::Registry, value: &mut f32, enabled: bool, t: Tokens) {
    let width = 104.0;
    let height = 24.0;
    let sense = if enabled { Sense::click_and_drag() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), sense);
    let resp = resp.on_hover_text(tl!("Thumbnail size"));
    let resp = if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    let pad = 6.0;
    let left = rect.min.x + pad;
    let right = rect.max.x - pad;
    let span = (right - left).max(1.0);
    if enabled
        && (resp.dragged() || resp.clicked())
        && let Some(pointer) = resp.interact_pointer_pos()
    {
        let frac = ((pointer.x - left) / span).clamp(0.0, 1.0);
        *value = THUMB_MIN + frac * (THUMB_MAX - THUMB_MIN);
    }
    let frac = ((*value - THUMB_MIN) / (THUMB_MAX - THUMB_MIN)).clamp(0.0, 1.0);
    let cy = rect.center().y;
    let kx = left + frac * span;
    let track_col = if enabled { t.separator } else { t.slider_disabled_track };
    let knob_col = if !enabled {
        t.slider_disabled_knob
    } else if resp.hovered() || resp.dragged() {
        t.text
    } else {
        t.text_dim
    };
    ui.painter().line_segment([pos2(left, cy), pos2(right, cy)], Stroke::new(2.0, track_col));
    ui.painter().circle_filled(pos2(kx, cy), 5.0, knob_col);
    resp.widget_info(|| egui::WidgetInfo::slider(enabled, f64::from(*value), tl!("Thumbnail size")));
    auto.add_response("projects.thumbSize", &resp, tl!("Thumbnail size"));
}

fn search_bar(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect, t: Tokens) {
    ui.painter().rect_filled(rect, 0.0, t.panel_bg);
    ui.painter().line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, t.separator));

    let inner = rect.shrink2(vec2(20.0, 7.0));
    let filter_area_w = 196.0;
    let field_rect = Rect::from_min_max(inner.min, pos2((inner.max.x - filter_area_w - 14.0).max(inner.min.x + 80.0), inner.max.y));
    let filter_rect = Rect::from_min_max(pos2(field_rect.max.x + 14.0, inner.min.y), inner.max);

    let mut field_ui = ui.new_child(UiBuilder::new().id_salt("projects-search-field").max_rect(field_rect).layout(Layout::left_to_right(Align::Center)));
    let label = tl!("Search projects");
    let response = field_ui
        .scope(|ui| {
            ui.visuals_mut().extreme_bg_color = t.field_bg;
            ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0, t.field_border);
            ui.visuals_mut().widgets.hovered.bg_stroke = Stroke::new(1.0, t.accent);
            ui.visuals_mut().selection.stroke = Stroke::new(1.5, t.accent);
            ui.visuals_mut().weak_text_color = Some(t.text_dim);
            ui.add_sized(
                field_rect.size(),
                TextEdit::singleline(&mut app.projects.query).hint_text(label).font(Tokens::ui(13.5)).margin(egui::Margin::symmetric(10, 6)),
            )
        })
        .inner;
    if std::mem::take(&mut app.projects.focus_search) {
        response.request_focus();
    }
    app.auto.add_response("projects.search", &response, label);
    if response.has_focus() && crate::framework::escape_pressed(ui.ctx()) {
        if app.projects.query.is_empty() {
            app.projects.search_open = false;
        } else {
            app.projects.query.clear();
        }
    }

    let mut filter_ui = ui.new_child(UiBuilder::new().id_salt("projects-filter-by").max_rect(filter_rect).layout(Layout::left_to_right(Align::Center)));
    filter_ui.spacing_mut().item_spacing.x = 8.0;
    filter_ui.label(RichText::new(tl!("Filter by")).font(Tokens::ui(12.5)).color(t.text_dim));

    let combo_w = (filter_ui.available_width()).max(96.0);
    let (combo_rect, combo_resp) = filter_ui.allocate_exact_size(vec2(combo_w, 28.0), Sense::click());
    let combo_resp = combo_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let combo_bg = if combo_resp.hovered() { t.hover } else { t.field_bg };
    filter_ui.painter().rect(combo_rect, 4.0, combo_bg, Stroke::new(1.0, t.separator), egui::StrokeKind::Inside);
    let filter_text = app.projects.filter_by.label();
    let g = filter_ui.painter().layout_no_wrap(filter_text.to_owned(), Tokens::ui(12.5), t.text);
    filter_ui.painter().galley(pos2(combo_rect.min.x + 10.0, combo_rect.center().y - g.size().y / 2.0), g, t.text);
    let chev = Rect::from_center_size(pos2(combo_rect.max.x - 14.0, combo_rect.center().y), vec2(12.0, 12.0));
    icons::paint(filter_ui.painter(), chev, Icon::ChevronDown, t.text_dim);
    combo_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, format!("{}: {filter_text}", tl!("Filter by"))));
    app.auto.add_response("projects.filterBy", &combo_resp, filter_text);

    let popup_id = egui::Id::unique("projects-filter-popup");
    if combo_resp.clicked() {
        let open = ui.ctx().data(|d| d.get_temp::<bool>(popup_id).unwrap_or(false));
        ui.ctx().data_mut(|d| d.insert_temp(popup_id, !open));
    }
    if ui.ctx().data(|d| d.get_temp::<bool>(popup_id).unwrap_or(false)) {
        let area = egui::Area::new(popup_id.with("area")).order(egui::Order::Foreground).fixed_pos(pos2(combo_rect.min.x, combo_rect.max.y + 3.0)).show(
            ui.ctx(),
            |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(combo_rect.width());
                    ui.with_layout(Layout::top_down_justified(Align::Min), |ui| {
                        for (mode, id) in [(FilterBy::Name, "name"), (FilterBy::Folder, "folder"), (FilterBy::All, "all")] {
                            let r = ui.selectable_label(app.projects.filter_by == mode, mode.label());
                            app.auto.add_response(&format!("projects.filterBy.{id}"), &r, mode.label());
                            if r.clicked() {
                                app.projects.filter_by = mode;
                                ui.ctx().data_mut(|d| d.insert_temp(popup_id, false));
                            }
                        }
                    });
                });
            },
        );
        if area.response.clicked_elsewhere() && !combo_resp.clicked() {
            ui.ctx().data_mut(|d| d.insert_temp(popup_id, false));
        }
    }
}

fn sidebar(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect, t: Tokens) -> Option<Action> {
    let mut action = None;
    ui.painter().rect_filled(rect, 0.0, t.app_bg);
    let inner = rect.shrink2(vec2(10.0, 12.0));
    let mut sb = ui.new_child(UiBuilder::new().id_salt("projects-sidebar").max_rect(inner).layout(Layout::top_down(Align::Min)));
    sb.set_clip_rect(rect);

    egui::ScrollArea::vertical().id_salt("projects-sidebar-scroll").auto_shrink([false, false]).show(&mut sb, |ui| {
        ui.label(RichText::new(tl!("Local Library")).font(Tokens::semibold(11.5)).color(t.text_faint));
        ui.add_space(6.0);

        let all_selected = app.projects.current_folder.is_empty();
        let all_resp = sidebar_row(ui, "projects.sidebar.all", tl!("All Projects"), 0, all_selected, t, &mut app.auto);
        if all_resp.clicked() {
            action = Some(Action::OpenFolder(String::new()));
        }

        let folders = app.projects.listing.folders.clone();
        for (idx, folder) in folders.iter().enumerate() {
            let depth = folder.matches('/').count().max(folder.matches('\\').count()) + 1;
            let name = Path::new(folder).file_name().and_then(|n| n.to_str()).unwrap_or(folder.as_str());
            let selected = app.projects.current_folder == *folder;
            let resp = sidebar_row(ui, &format!("projects.sidebar.folder.{idx}"), name, depth, selected, t, &mut app.auto);
            if resp.clicked() {
                action = Some(Action::OpenFolder(folder.clone()));
            }
        }

        if let Some(folder_path) = app.projects.listing.folder.clone() {
            ui.add_space(14.0);
            ui.separator();
            ui.add_space(8.0);
            ui.label(RichText::new(tl!("Folder Location")).font(Tokens::semibold(11.5)).color(t.text_faint));
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(&folder_path).font(Tokens::ui(11.5)).color(t.text_dim)).truncate()).on_hover_text(&folder_path);
            ui.add_space(6.0);
            let change = ui
                .add(Button::new(RichText::new(tl!("Choose Projects Folder…")).font(Tokens::ui(12.0)).color(t.text)).corner_radius(4.0))
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            app.auto.add_response("projects.sidebar.chooseFolder", &change, tl!("Choose Projects Folder…"));
            if change.clicked() {
                action = Some(Action::ChooseFolder);
            }
        }
    });

    action
}

fn sidebar_row(ui: &mut Ui, id: &str, label: &str, depth: usize, selected: bool, t: Tokens, auto: &mut crate::automation::Registry) -> egui::Response {
    let indent = depth as f32 * 14.0;
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 26.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if selected {
        ui.painter().rect_filled(rect, 4.0, t.row_selected);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, 4.0, t.hover);
    }
    let icon_rect = Rect::from_center_size(pos2(rect.min.x + 12.0 + indent, rect.center().y), vec2(13.0, 13.0));
    icons::paint(ui.painter(), icon_rect, Icon::Folder, if selected { t.text } else { t.text_dim });
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_owned(), Tokens::ui(12.5), if selected { t.text } else { t.text_dim });
    job.wrap.max_width = (rect.max.x - (icon_rect.max.x + 8.0) - 6.0).max(1.0);
    job.wrap.max_rows = 1;
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(pos2(icon_rect.max.x + 7.0, rect.center().y - galley.size().y / 2.0), galley, if selected { t.text } else { t.text_dim });
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, label));
    auto.add_response(id, &resp, label);
    resp
}

fn main_canvas(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect, t: Tokens) -> Option<Action> {
    let mut action = None;
    let pad = 24.0;
    let inner = rect.shrink2(vec2(pad, 0.0));
    let mut content = ui.new_child(UiBuilder::new().id_salt("projects-canvas").max_rect(inner).layout(Layout::top_down(Align::Min)));
    content.set_clip_rect(rect);

    let query = app.projects.query.trim().to_lowercase();
    let filter_by = app.projects.filter_by;
    let sort_by = app.projects.sort_by;
    let sort_desc = app.projects.sort_desc;
    let current_folder = app.projects.current_folder.clone();

    // Collect indices matching search & current folder, then sort.
    let mut library_indices: Vec<usize> = app
        .projects
        .listing
        .projects
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            let in_folder = if !query.is_empty() || current_folder.is_empty() {
                // When searching, search across all folders. At root without sidebar, show all projects
                // unless inside a specific subfolder (or direct children when folders exist? Show all at root
                // if flat, or direct children when inside a chosen subfolder).
                current_folder.is_empty() || p.folder == current_folder || p.folder.starts_with(&format!("{current_folder}/"))
            } else {
                p.folder == current_folder
            };
            in_folder && matches_query(p, &query, filter_by)
        })
        .map(|(i, _)| i)
        .collect();
    sort_indices(&mut library_indices, &app.projects.listing.projects, sort_by, sort_desc);

    let mut recent_indices: Vec<usize> = app
        .projects
        .listing
        .recent
        .iter()
        .enumerate()
        .filter(|(_, p)| current_folder.is_empty() && matches_query(p, &query, filter_by))
        .map(|(i, _)| i)
        .collect();
    sort_indices(&mut recent_indices, &app.projects.listing.recent, sort_by, sort_desc);

    // Direct child subfolders of `current_folder` (shown when not searching and inside a folder or when folders exist).
    let child_folders: Vec<String> =
        if query.is_empty() { app.projects.listing.folders.iter().filter(|f| direct_child_folder(f, &current_folder)).cloned().collect() } else { Vec::new() };

    // Keep track of duplicate names for disambiguation & accessibility.
    let mut name_counts: HashMap<String, usize> = HashMap::new();
    for entry in &app.projects.listing.projects {
        *name_counts.entry(entry.name.to_lowercase()).or_insert(0) += 1;
    }

    let total_count = library_indices.len() + recent_indices.len();
    if app.projects.announced_count != Some(total_count) {
        app.projects.announced_count = Some(total_count);
        let message = tlf!("{count} projects", count = total_count);
        announce(ui.ctx(), &message);
    }

    // Preload any thumbnail textures needed for visible entries.
    let ctx = ui.ctx().clone();
    for &idx in &library_indices {
        if let Some(thumb) = app.projects.listing.projects[idx].thumbnail.clone() {
            ensure_thumb(&mut app.projects.thumbs, &ctx, &thumb);
        }
    }
    for &idx in &recent_indices {
        if let Some(thumb) = app.projects.listing.recent[idx].thumbnail.clone() {
            ensure_thumb(&mut app.projects.thumbs, &ctx, &thumb);
        }
    }

    egui::ScrollArea::vertical().id_salt("projects-scroll").auto_shrink([false, false]).show(&mut content, |ui| {
        ui.add_space(20.0);

        if let Some(error) = app.projects.listing.error.clone() {
            let message = tlf!("Could not read the Projects folder. {error}", error);
            ui.horizontal(|ui| {
                ui.label(RichText::new(&message).color(t.danger));
                if pill_button(ui, &mut app.auto, "projects.retry", tl!("Retry"), true, t).clicked() {
                    app.projects.action_error = None;
                    app.projects.announced_count = None;
                    action = Some(Action::Refresh);
                }
            });
            ui.add_space(12.0);
        }

        if let Some(error) = app.projects.action_error.as_deref() {
            ui.label(RichText::new(error).color(t.danger));
            ui.add_space(10.0);
        }

        let view_data = ViewData {
            child_folders: &child_folders,
            library_indices: &library_indices,
            recent_indices: &recent_indices,
            name_counts: &name_counts,
            query: &query,
            tokens: t,
        };
        match app.projects.view {
            ViewMode::Grid => {
                if let Some(a) = grid_view(app, ui, &view_data) {
                    action = Some(a);
                }
            }
            ViewMode::List => {
                if let Some(a) = list_view(app, ui, &view_data) {
                    action = Some(a);
                }
            }
        }

        ui.add_space(24.0);
    });

    action
}

struct ViewData<'a> {
    child_folders: &'a [String],
    library_indices: &'a [usize],
    recent_indices: &'a [usize],
    name_counts: &'a HashMap<String, usize>,
    query: &'a str,
    tokens: Tokens,
}

fn grid_view(app: &mut FilmcraftApp, ui: &mut Ui, v: &ViewData<'_>) -> Option<Action> {
    let t = v.tokens;
    let mut action = None;
    let available = ui.available_width().max(1.0);
    let gap = 22.0;
    let card_w = app.projects.thumb_width.clamp(THUMB_MIN, THUMB_MAX).min(available);
    let cols = ((available + gap) / (card_w + gap)).floor().max(1.0) as usize;
    let thumb_h = (card_w * 9.0 / 16.0).round();
    let show_info = app.projects.show_info;

    #[derive(Clone)]
    enum GridItem {
        NewProject,
        Folder(String),
        Library(usize),
    }

    let mut items = Vec::with_capacity(1 + v.child_folders.len() + v.library_indices.len());
    if v.query.is_empty() {
        items.push(GridItem::NewProject);
        for folder in v.child_folders {
            items.push(GridItem::Folder(folder.clone()));
        }
    }
    for &idx in v.library_indices {
        items.push(GridItem::Library(idx));
    }

    if items.is_empty() && app.projects.listing.error.is_none() {
        empty_state(ui, Icon::Search, tl!("No library projects match your search."), t);
    } else {
        for row in items.chunks(cols) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for item in row {
                    match item {
                        GridItem::NewProject => {
                            if let Some(a) = new_project_card(app, ui, card_w, thumb_h, show_info, t) {
                                action = Some(a);
                            }
                        }
                        GridItem::Folder(folder) => {
                            if let Some(a) = folder_card(app, ui, folder, card_w, thumb_h, show_info, t) {
                                action = Some(a);
                            }
                        }
                        GridItem::Library(idx) => {
                            let ctx = CardCtx {
                                prefix: "projects.library",
                                is_recent: false,
                                width: card_w,
                                thumb_h,
                                show_info,
                                name_counts: v.name_counts,
                                tokens: t,
                            };
                            if let Some(a) = project_card(app, ui, *idx, &ctx) {
                                action = Some(a);
                            }
                        }
                    }
                }
            });
            ui.add_space(20.0);
        }
    }

    if !v.recent_indices.is_empty() {
        ui.add_space(8.0);
        ui.label(RichText::new(tl!("Recent")).font(Tokens::semibold(15.0)).color(t.text));
        ui.add_space(12.0);
        let empty_counts = HashMap::new();
        let ctx = CardCtx { prefix: "projects.recent", is_recent: true, width: card_w, thumb_h, show_info, name_counts: &empty_counts, tokens: t };
        for row in v.recent_indices.chunks(cols) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for &idx in row {
                    if let Some(a) = project_card(app, ui, idx, &ctx) {
                        action = Some(a);
                    }
                }
            });
            ui.add_space(20.0);
        }
    }

    action
}

fn paint_card_frame(painter: &egui::Painter, outer_rect: Rect, hovered: bool, focused: bool, t: Tokens) {
    let inner_rect = outer_rect.shrink(2.5);
    // Steady dark hairline around the thumbnail itself so there is a crisp gap inside the highlight ring.
    painter.rect_stroke(inner_rect, 5.0, Stroke::new(1.0, t.app_bg), egui::StrokeKind::Outside);
    let ring = if hovered {
        Some(Stroke::new(2.0, t.accent))
    } else if focused {
        Some(Stroke::new(2.0, t.focus))
    } else {
        None
    };
    if let Some(stroke) = ring {
        painter.rect_stroke(outer_rect, 7.0, stroke, egui::StrokeKind::Inside);
    }
}

fn new_project_card(app: &mut FilmcraftApp, ui: &mut Ui, width: f32, thumb_h: f32, show_info: bool, t: Tokens) -> Option<Action> {
    let info_h = if show_info { 34.0 } else { 0.0 };
    let total_h = thumb_h + 28.0 + info_h;
    let (rect, resp) = ui.push_id("projects-new-card", |ui| ui.allocate_exact_size(vec2(width, total_h), Sense::click())).inner;
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let label = tl!("New Project");
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    if std::mem::take(&mut app.projects.focus_new) {
        resp.request_focus();
    }

    let outer_rect = Rect::from_min_size(rect.min, vec2(width, thumb_h));
    let thumb_rect = outer_rect.shrink(2.5);
    let fill = t.control_surface;
    let painter = ui.painter();
    painter.rect_filled(thumb_rect, 5.0, fill);

    // Center rounded-square badge with Botanical 5-petal mark + bottom-right '+' circle badge
    let badge_side = (thumb_rect.height() * 0.48).clamp(38.0, 68.0);
    let badge_rect = Rect::from_center_size(thumb_rect.center(), vec2(badge_side, badge_side));
    painter.rect_filled(badge_rect, badge_side * 0.24, t.hover);
    let petals_rect = Rect::from_center_size(badge_rect.center(), vec2(badge_side * 0.68, badge_side * 0.68));
    crate::brand::paint_petals(painter, ui.ctx(), petals_rect, t.text_dim);

    let plus_r = (badge_side * 0.22).clamp(8.5, 13.5);
    let plus_center = pos2(badge_rect.max.x - plus_r * 0.15, badge_rect.max.y - plus_r * 0.15);
    painter.circle_filled(plus_center, plus_r + 1.5, fill);
    painter.circle_filled(plus_center, plus_r, t.text_dim);
    let arm = plus_r * 0.48;
    let plus_stroke = Stroke::new((plus_r * 0.22).max(1.8), fill);
    painter.line_segment([pos2(plus_center.x - arm, plus_center.y), pos2(plus_center.x + arm, plus_center.y)], plus_stroke);
    painter.line_segment([pos2(plus_center.x, plus_center.y - arm), pos2(plus_center.x, plus_center.y + arm)], plus_stroke);

    paint_card_frame(painter, outer_rect, resp.hovered(), resp.has_focus(), t);

    // Title
    let title_col = if resp.hovered() || resp.has_focus() { t.text } else { t.text_dim };
    paint_centered_line(painter, label, Tokens::semibold(13.5), title_col, rect.center().x, outer_rect.max.y + 10.0, width - 8.0);

    if show_info {
        let details = tlf!("{w} x {h} - 0 Timelines", w = 1920, h = 1080);
        paint_centered_line(painter, &details, Tokens::ui(11.5), t.text_dim, rect.center().x, outer_rect.max.y + 30.0, width - 8.0);
        let today = format_modified(Some(SystemTime::now()));
        let modified_line = tlf!("Date Modified: {date}", date = today);
        paint_centered_line(painter, &modified_line, Tokens::ui(11.0), t.text_faint, rect.center().x, outer_rect.max.y + 46.0, width - 8.0);
    }

    if resp.gained_focus() {
        resp.scroll_to_me(None);
    }
    app.auto.add_response("projects.newCard", &resp, label);

    let activated = resp.clicked() || (resp.has_focus() && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter)));
    activated.then_some(Action::NewProject)
}

fn folder_card(app: &mut FilmcraftApp, ui: &mut Ui, folder: &str, width: f32, thumb_h: f32, show_info: bool, t: Tokens) -> Option<Action> {
    let info_h = if show_info { 34.0 } else { 0.0 };
    let total_h = thumb_h + 28.0 + info_h;
    let name = Path::new(folder).file_name().and_then(|n| n.to_str()).unwrap_or(folder);
    let (rect, resp) = ui.push_id(("projects-folder", folder), |ui| ui.allocate_exact_size(vec2(width, total_h), Sense::click())).inner;
    let resp = resp.on_hover_text(folder).on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));

    let outer_rect = Rect::from_min_size(rect.min, vec2(width, thumb_h));
    let thumb_rect = outer_rect.shrink(2.5);
    let painter = ui.painter();
    painter.rect_filled(thumb_rect, 5.0, t.control_surface);
    let icon_size = (thumb_rect.height() * 0.38).clamp(28.0, 52.0);
    icons::paint(painter, Rect::from_center_size(thumb_rect.center(), vec2(icon_size, icon_size)), Icon::Folder, t.text_dim);
    paint_card_frame(painter, outer_rect, resp.hovered(), resp.has_focus(), t);

    let title_col = if resp.hovered() || resp.has_focus() { t.text } else { t.text_dim };
    paint_centered_line(painter, name, Tokens::semibold(13.5), title_col, rect.center().x, outer_rect.max.y + 10.0, width - 8.0);
    if show_info {
        let count = app.projects.listing.projects.iter().filter(|p| p.folder == folder || p.folder.starts_with(&format!("{folder}/"))).count();
        let sub = tlf!("{count} projects", count = count);
        paint_centered_line(painter, &sub, Tokens::ui(11.5), t.text_dim, rect.center().x, outer_rect.max.y + 30.0, width - 8.0);
    }

    if resp.gained_focus() {
        resp.scroll_to_me(None);
    }
    app.auto.add_response(&format!("projects.folder.{folder}"), &resp, name);

    let activated = resp.clicked() || (resp.has_focus() && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter)));
    activated.then(|| Action::OpenFolder(folder.to_owned()))
}

struct CardCtx<'a> {
    prefix: &'a str,
    is_recent: bool,
    width: f32,
    thumb_h: f32,
    show_info: bool,
    name_counts: &'a HashMap<String, usize>,
    tokens: Tokens,
}

fn project_card(app: &mut FilmcraftApp, ui: &mut Ui, index: usize, c: &CardCtx<'_>) -> Option<Action> {
    let t = c.tokens;
    let entry = if c.is_recent { &app.projects.listing.recent[index] } else { &app.projects.listing.projects[index] };
    let path = entry.path.clone();
    let name = entry.name.clone();
    let entry_folder = entry.folder.clone();
    let modified = entry.modified;
    let width_px = entry.width;
    let height_px = entry.height;
    let timelines = entry.timelines;
    let thumb_tex = entry.thumbnail.as_deref().and_then(|p| app.projects.thumbs.get(p)).and_then(|cached| cached.texture.clone());

    let dup_folder = (!c.is_recent && c.name_counts.get(&name.to_lowercase()).copied().unwrap_or_default() > 1)
        .then(|| if entry_folder.is_empty() { tl!("Library folder").to_string() } else { entry_folder.clone() });

    let extra_h = if c.show_info {
        36.0
    } else if dup_folder.is_some() {
        16.0
    } else {
        0.0
    };
    let total_h = c.thumb_h + 28.0 + extra_h;
    let (rect, resp) = ui.push_id(&path, |ui| ui.allocate_exact_size(vec2(c.width, total_h), Sense::click())).inner;
    let resp = resp.on_hover_text(&path).on_hover_cursor(egui::CursorIcon::PointingHand);

    let modified_text = format_modified(modified);
    let access_label = match &dup_folder {
        Some(folder) => format!("{name}, {folder}, {}", tlf!("Modified {date}", date = modified_text)),
        None => format!("{name}, {}", tlf!("Modified {date}", date = modified_text)),
    };
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &access_label));

    let outer_rect = Rect::from_min_size(rect.min, vec2(c.width, c.thumb_h));
    let thumb_rect = outer_rect.shrink(2.5);
    let painter = ui.painter();
    painter.rect_filled(thumb_rect, 5.0, t.control_well);

    if let Some(tex) = thumb_tex {
        paint_cover_texture(painter, thumb_rect, &tex, 5.0);
    } else {
        let mark_size = (thumb_rect.height() * 0.36).clamp(24.0, 48.0);
        let mark_rect = Rect::from_center_size(thumb_rect.center(), vec2(mark_size, mark_size));
        crate::brand::paint_petals(painter, ui.ctx(), mark_rect, t.separator);
    }

    paint_card_frame(painter, outer_rect, resp.hovered(), resp.has_focus(), t);

    let title_col = if resp.hovered() || resp.has_focus() { t.text } else { t.text_dim };
    paint_centered_line(painter, &name, Tokens::semibold(13.5), title_col, rect.center().x, outer_rect.max.y + 10.0, c.width - 8.0);

    if c.show_info {
        let info_line = format_resolution_timelines(width_px, height_px, timelines);
        paint_centered_line(painter, &info_line, Tokens::ui(11.5), t.text_dim, rect.center().x, outer_rect.max.y + 30.0, c.width - 8.0);
        let date_line = tlf!("Date Modified: {date}", date = modified_text);
        paint_centered_line(painter, &date_line, Tokens::ui(11.0), t.text_faint, rect.center().x, outer_rect.max.y + 46.0, c.width - 8.0);
    } else if let Some(folder) = &dup_folder {
        paint_centered_line(painter, folder, Tokens::ui(11.5), t.text_faint, rect.center().x, outer_rect.max.y + 29.0, c.width - 8.0);
    }

    if resp.gained_focus() {
        resp.scroll_to_me(None);
    }
    app.auto.add_response(&format!("{}.{index}", c.prefix), &resp, &name);

    let mut action = None;
    let activated = resp.clicked() || (resp.has_focus() && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter)));
    if activated {
        action = Some(Action::OpenProject(path.clone()));
    }

    resp.context_menu(|ui| {
        if ui.button(tl!("Open")).clicked() {
            action = Some(Action::OpenProject(path.clone()));
            ui.close();
        }
        if !c.is_recent && ui.button(tl!("Rename…")).clicked() {
            action = Some(Action::PromptRename(path.clone(), name.clone()));
            ui.close();
        }
        if ui.button(tl!("Export…")).clicked() {
            action = Some(Action::ExportProject(path.clone()));
            ui.close();
        }
    });

    action
}

fn list_view(app: &mut FilmcraftApp, ui: &mut Ui, v: &ViewData<'_>) -> Option<Action> {
    let t = v.tokens;
    let mut action = None;
    let total_w = ui.available_width().max(320.0);
    let col_res = 120.0;
    let col_tl = 100.0;
    let col_mod = 190.0;
    let col_name = (total_w - col_res - col_tl - col_mod).max(140.0);

    // Table header
    let (hdr_rect, _) = ui.allocate_exact_size(vec2(total_w, 28.0), Sense::hover());
    ui.painter().line_segment([hdr_rect.left_bottom(), hdr_rect.right_bottom()], Stroke::new(1.0, t.separator));
    let mut hx = hdr_rect.min.x;
    let name_hdr = Rect::from_min_size(pos2(hx, hdr_rect.min.y), vec2(col_name, 28.0));
    let name_resp = ui.interact(name_hdr, egui::Id::unique("projects-list-hdr-name"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let name_arrow = if app.projects.sort_by == SortBy::Name { if app.projects.sort_desc { " ▼" } else { " ▲" } } else { "" };
    paint_left_line(
        ui.painter(),
        &format!("{}{name_arrow}", tl!("Name")),
        Tokens::semibold(12.0),
        t.text_dim,
        name_hdr.min.x + 10.0,
        name_hdr.center().y,
        col_name - 16.0,
    );
    if name_resp.clicked() {
        if app.projects.sort_by == SortBy::Name {
            app.projects.sort_desc = !app.projects.sort_desc;
        } else {
            app.projects.sort_by = SortBy::Name;
            app.projects.sort_desc = false;
        }
    }
    hx += col_name;
    paint_left_line(ui.painter(), tl!("Resolution"), Tokens::semibold(12.0), t.text_dim, hx + 8.0, hdr_rect.center().y, col_res - 12.0);
    hx += col_res;
    paint_left_line(ui.painter(), tl!("Timelines"), Tokens::semibold(12.0), t.text_dim, hx + 8.0, hdr_rect.center().y, col_tl - 12.0);
    hx += col_tl;
    let mod_hdr = Rect::from_min_size(pos2(hx, hdr_rect.min.y), vec2(col_mod, 28.0));
    let mod_resp = ui.interact(mod_hdr, egui::Id::unique("projects-list-hdr-mod"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let mod_arrow = if app.projects.sort_by == SortBy::DateModified { if app.projects.sort_desc { " ▼" } else { " ▲" } } else { "" };
    paint_left_line(
        ui.painter(),
        &format!("{}{mod_arrow}", tl!("Date Modified")),
        Tokens::semibold(12.0),
        t.text_dim,
        mod_hdr.min.x + 8.0,
        mod_hdr.center().y,
        col_mod - 12.0,
    );
    if mod_resp.clicked() {
        if app.projects.sort_by == SortBy::DateModified {
            app.projects.sort_desc = !app.projects.sort_desc;
        } else {
            app.projects.sort_by = SortBy::DateModified;
            app.projects.sort_desc = true;
        }
    }

    ui.add_space(4.0);
    let mut row_i = 0usize;

    if v.query.is_empty() {
        let (rect, resp) = ui.push_id("projects-list-new", |ui| ui.allocate_exact_size(vec2(total_w, 34.0), Sense::click())).inner;
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        draw_list_row_bg(ui.painter(), rect, row_i, resp.hovered(), resp.has_focus(), t);
        let icon_r = Rect::from_center_size(pos2(rect.min.x + 20.0, rect.center().y), vec2(15.0, 15.0));
        let fg = if resp.hovered() || resp.has_focus() { t.text } else { t.text_dim };
        crate::brand::paint_petals(ui.painter(), ui.ctx(), icon_r, fg);
        paint_left_line(ui.painter(), tl!("New Project"), Tokens::semibold(13.0), fg, rect.min.x + 36.0, rect.center().y, col_name - 42.0);
        paint_left_line(ui.painter(), "1920 x 1080", Tokens::ui(12.0), t.text_dim, rect.min.x + col_name + 8.0, rect.center().y, col_res - 12.0);
        paint_left_line(ui.painter(), "0", Tokens::ui(12.0), t.text_dim, rect.min.x + col_name + col_res + 8.0, rect.center().y, col_tl - 12.0);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tl!("New Project")));
        app.auto.add_response("projects.newCard", &resp, tl!("New Project"));
        if resp.clicked() || (resp.has_focus() && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter))) {
            action = Some(Action::NewProject);
        }
        row_i += 1;

        for folder in v.child_folders {
            let name = Path::new(folder).file_name().and_then(|n| n.to_str()).unwrap_or(folder.as_str());
            let (rect, resp) = ui.push_id(("projects-list-folder", folder), |ui| ui.allocate_exact_size(vec2(total_w, 34.0), Sense::click())).inner;
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            draw_list_row_bg(ui.painter(), rect, row_i, resp.hovered(), resp.has_focus(), t);
            let icon_r = Rect::from_center_size(pos2(rect.min.x + 20.0, rect.center().y), vec2(15.0, 15.0));
            icons::paint(ui.painter(), icon_r, Icon::Folder, t.text_dim);
            let fg = if resp.hovered() || resp.has_focus() { t.text } else { t.text_dim };
            paint_left_line(ui.painter(), name, Tokens::ui(13.0), fg, rect.min.x + 36.0, rect.center().y, col_name - 42.0);
            paint_left_line(ui.painter(), tl!("Folder"), Tokens::ui(12.0), t.text_faint, rect.min.x + col_name + 8.0, rect.center().y, col_res - 12.0);
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
            app.auto.add_response(&format!("projects.folder.{folder}"), &resp, name);
            if resp.clicked() || (resp.has_focus() && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter))) {
                action = Some(Action::OpenFolder(folder.clone()));
            }
            row_i += 1;
        }
    }

    if v.library_indices.is_empty() && !v.query.is_empty() && app.projects.listing.error.is_none() {
        ui.add_space(12.0);
        empty_state(ui, Icon::Search, tl!("No library projects match your search."), t);
    }

    let lib_cols =
        ListRowCtx { prefix: "projects.library", is_recent: false, total_w, col_name, col_res, col_tl, col_mod, name_counts: v.name_counts, tokens: t };
    for &idx in v.library_indices {
        if let Some(a) = project_list_row(app, ui, idx, row_i, &lib_cols) {
            action = Some(a);
        }
        row_i += 1;
    }

    if !v.recent_indices.is_empty() {
        ui.add_space(16.0);
        ui.label(RichText::new(tl!("Recent")).font(Tokens::semibold(14.0)).color(t.text));
        ui.add_space(6.0);
        let empty_counts = HashMap::new();
        let rec_cols =
            ListRowCtx { prefix: "projects.recent", is_recent: true, total_w, col_name, col_res, col_tl, col_mod, name_counts: &empty_counts, tokens: t };
        for &idx in v.recent_indices {
            if let Some(a) = project_list_row(app, ui, idx, row_i, &rec_cols) {
                action = Some(a);
            }
            row_i += 1;
        }
    }

    action
}

struct ListRowCtx<'a> {
    prefix: &'a str,
    is_recent: bool,
    total_w: f32,
    col_name: f32,
    col_res: f32,
    col_tl: f32,
    col_mod: f32,
    name_counts: &'a HashMap<String, usize>,
    tokens: Tokens,
}

fn project_list_row(app: &mut FilmcraftApp, ui: &mut Ui, index: usize, row_i: usize, c: &ListRowCtx<'_>) -> Option<Action> {
    let t = c.tokens;
    let entry = if c.is_recent { &app.projects.listing.recent[index] } else { &app.projects.listing.projects[index] };
    let path = entry.path.clone();
    let name = entry.name.clone();
    let folder = entry.folder.clone();
    let modified_text = format_modified(entry.modified);
    let res_text = match (entry.width, entry.height) {
        (Some(w), Some(h)) => format!("{w} x {h}"),
        _ => "—".to_owned(),
    };
    let tl_text = entry.timelines.map_or_else(|| "—".to_owned(), |n| n.to_string());
    let dup = !c.is_recent && c.name_counts.get(&name.to_lowercase()).copied().unwrap_or_default() > 1;
    let shown_name = if dup {
        let f = if folder.is_empty() { tl!("Library folder") } else { folder.as_str() };
        format!("{name} ({f})")
    } else {
        name.clone()
    };

    let (rect, resp) = ui.push_id(("list", &path), |ui| ui.allocate_exact_size(vec2(c.total_w, 34.0), Sense::click())).inner;
    let resp = resp.on_hover_text(&path).on_hover_cursor(egui::CursorIcon::PointingHand);
    draw_list_row_bg(ui.painter(), rect, row_i, resp.hovered(), resp.has_focus(), t);

    let fg = if resp.hovered() || resp.has_focus() { t.text } else { t.text_dim };
    let icon_r = Rect::from_center_size(pos2(rect.min.x + 20.0, rect.center().y), vec2(14.0, 14.0));
    icons::paint(ui.painter(), icon_r, Icon::Film, fg);
    paint_left_line(ui.painter(), &shown_name, Tokens::ui(13.0), fg, rect.min.x + 36.0, rect.center().y, c.col_name - 42.0);
    paint_left_line(ui.painter(), &res_text, Tokens::ui(12.0), t.text_dim, rect.min.x + c.col_name + 8.0, rect.center().y, c.col_res - 12.0);
    paint_left_line(ui.painter(), &tl_text, Tokens::ui(12.0), t.text_dim, rect.min.x + c.col_name + c.col_res + 8.0, rect.center().y, c.col_tl - 12.0);
    paint_left_line(
        ui.painter(),
        &modified_text,
        Tokens::ui(12.0),
        t.text_dim,
        rect.min.x + c.col_name + c.col_res + c.col_tl + 8.0,
        rect.center().y,
        c.col_mod - 12.0,
    );

    let access_label = format!("{shown_name}, {}", tlf!("Modified {date}", date = modified_text));
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &access_label));
    if resp.gained_focus() {
        resp.scroll_to_me(None);
    }
    app.auto.add_response(&format!("{}.{index}", c.prefix), &resp, &name);

    let mut action = None;
    if resp.clicked() || (resp.has_focus() && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter))) {
        action = Some(Action::OpenProject(path.clone()));
    }
    resp.context_menu(|ui| {
        if ui.button(tl!("Open")).clicked() {
            action = Some(Action::OpenProject(path.clone()));
            ui.close();
        }
        if !c.is_recent && ui.button(tl!("Rename…")).clicked() {
            action = Some(Action::PromptRename(path.clone(), name.clone()));
            ui.close();
        }
        if ui.button(tl!("Export…")).clicked() {
            action = Some(Action::ExportProject(path.clone()));
            ui.close();
        }
    });
    action
}

fn draw_list_row_bg(painter: &egui::Painter, rect: Rect, row_i: usize, hovered: bool, focused: bool, t: Tokens) {
    if hovered {
        painter.rect_filled(rect, 4.0, t.hover);
    } else if row_i % 2 == 1 {
        painter.rect_filled(rect, 4.0, t.row_alt);
    }
    if focused {
        painter.rect_stroke(rect, 4.0, Stroke::new(1.5, t.focus), egui::StrokeKind::Inside);
    }
}

fn footer_bar(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect, t: Tokens) -> Option<Action> {
    let mut action = None;
    ui.painter().rect_filled(rect, 0.0, t.panel_bg);
    ui.painter().line_segment([rect.left_top(), rect.right_top()], Stroke::new(1.0, t.separator));

    let inner = rect.shrink2(vec2(20.0, 0.0));
    let mut row = ui.new_child(UiBuilder::new().id_salt("projects-footer").max_rect(inner).layout(Layout::left_to_right(Align::Center)));
    row.spacing_mut().item_spacing.x = 10.0;

    let exportable: Vec<(String, String)> =
        app.projects.listing.projects.iter().chain(app.projects.listing.recent.iter()).map(|e| (e.name.clone(), e.path.clone())).collect();
    let export_resp = pill_button(&mut row, &mut app.auto, "projects.export", tl!("Export"), !exportable.is_empty(), t);
    let export_popup = egui::Id::unique("projects-export-popup");
    if export_resp.clicked() {
        if exportable.len() == 1 {
            action = Some(Action::ExportProject(exportable[0].1.clone()));
        } else {
            let open = ui.ctx().data(|d| d.get_temp::<bool>(export_popup).unwrap_or(false));
            ui.ctx().data_mut(|d| d.insert_temp(export_popup, !open));
        }
    }
    if ui.ctx().data(|d| d.get_temp::<bool>(export_popup).unwrap_or(false)) {
        let popup_h = (exportable.len() as f32 * 26.0 + 16.0).min(240.0);
        let anchor = pos2(export_resp.rect.min.x, (export_resp.rect.min.y - popup_h - 6.0).max(8.0));
        let area = egui::Area::new(export_popup.with("area")).order(egui::Order::Foreground).fixed_pos(anchor).show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_min_width(200.0);
                egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                    ui.with_layout(Layout::top_down_justified(Align::Min), |ui| {
                        for (name, path) in &exportable {
                            if ui.button(name).clicked() {
                                action = Some(Action::ExportProject(path.clone()));
                                ui.ctx().data_mut(|d| d.insert_temp(export_popup, false));
                            }
                        }
                    });
                });
            });
        });
        if area.response.clicked_elsewhere() && !export_resp.clicked() {
            ui.ctx().data_mut(|d| d.insert_temp(export_popup, false));
        }
    }

    if pill_button(&mut row, &mut app.auto, "projects.import", tl!("Import"), true, t).clicked() {
        action = Some(Action::ImportProject);
    }

    row.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        if pill_button(ui, &mut app.auto, "projects.new", tl!("New Project"), true, t).clicked() {
            action = Some(Action::NewProject);
        }
    });

    action
}

fn dialogs(app: &mut FilmcraftApp, ctx: &egui::Context) -> Option<Action> {
    let mut action = None;

    if let Some(mut draft) = app.projects.new_folder_draft.take() {
        let mut keep = true;
        let mut submit = false;
        egui::Modal::new(egui::Id::unique("projects-new-folder-modal")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.heading(tl!("New Folder"));
            ui.add_space(8.0);
            let resp = ui.add(TextEdit::singleline(&mut draft).hint_text(tl!("Folder name")).desired_width(f32::INFINITY));
            if std::mem::take(&mut app.projects.focus_new_folder) {
                resp.request_focus();
            }
            app.auto.add_response("projects.newFolder.input", &resp, tl!("Folder name"));
            if resp.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
            ui.add_space(12.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let create = ui.add_enabled(!draft.trim().is_empty(), Button::new(tl!("Create")));
                app.auto.add_response("projects.newFolder.ok", &create, tl!("Create"));
                if create.clicked() {
                    submit = true;
                }
                let cancel = ui.button(tl!("Cancel"));
                app.auto.add_response("projects.newFolder.cancel", &cancel, tl!("Cancel"));
                if cancel.clicked() || crate::framework::escape_pressed(ctx) {
                    keep = false;
                }
            });
        });
        if submit && !draft.trim().is_empty() {
            let mut params = json!({"name": draft.trim()});
            if !app.projects.current_folder.is_empty() {
                params["parent"] = json!(app.projects.current_folder);
            }
            invoke(app, ctx, "projects.newFolder", params);
            action = Some(Action::Refresh);
        } else if keep {
            app.projects.new_folder_draft = Some(draft);
        }
    }

    if let Some((path, mut draft)) = app.projects.rename_draft.take() {
        let mut keep = true;
        let mut submit = false;
        egui::Modal::new(egui::Id::unique("projects-rename-modal")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.heading(tl!("Rename Project"));
            ui.add_space(8.0);
            let resp = ui.add(TextEdit::singleline(&mut draft).hint_text(tl!("Project name")).desired_width(f32::INFINITY));
            if std::mem::take(&mut app.projects.focus_rename) {
                resp.request_focus();
            }
            app.auto.add_response("projects.rename.input", &resp, tl!("Project name"));
            if resp.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
            ui.add_space(12.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let ok = ui.add_enabled(!draft.trim().is_empty(), Button::new(tl!("Rename")));
                app.auto.add_response("projects.rename.ok", &ok, tl!("Rename"));
                if ok.clicked() {
                    submit = true;
                }
                let cancel = ui.button(tl!("Cancel"));
                app.auto.add_response("projects.rename.cancel", &cancel, tl!("Cancel"));
                if cancel.clicked() || crate::framework::escape_pressed(ctx) {
                    keep = false;
                }
            });
        });
        if submit && !draft.trim().is_empty() {
            invoke(app, ctx, "projects.rename", json!({"path": path, "name": draft.trim()}));
            action = Some(Action::Refresh);
        } else if keep {
            app.projects.rename_draft = Some((path, draft));
        }
    }

    action
}

fn toolbar_icon(ui: &mut Ui, auto: &mut crate::automation::Registry, id: &str, icon: Icon, active: bool, t: Tokens, tip: &str) -> egui::Response {
    let resp = icons::button(ui, icon, 26.0, active, &t, tip).on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.has_focus() {
        ui.painter().rect_stroke(resp.rect, 4.0, Stroke::new(1.5, t.focus), egui::StrokeKind::Inside);
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, active, tip));
    auto.add_response(id, &resp, tip);
    resp
}

fn pill_button(ui: &mut Ui, auto: &mut crate::automation::Registry, id: &str, label: &str, enabled: bool, t: Tokens) -> egui::Response {
    let text_color = if enabled { t.text } else { t.text_faint };
    let text = RichText::new(label).font(Tokens::ui(13.0)).color(text_color);
    let response = ui
        .push_id(id, |ui| {
            let widgets = &mut ui.visuals_mut().widgets;
            widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
            widgets.inactive.bg_fill = Color32::TRANSPARENT;
            widgets.inactive.bg_stroke = Stroke::new(1.0, t.button_border);
            widgets.hovered.weak_bg_fill = t.hover;
            widgets.hovered.bg_fill = t.hover;
            widgets.hovered.bg_stroke = Stroke::new(1.0, t.text_dim);
            widgets.active.weak_bg_fill = t.pressed;
            widgets.active.bg_fill = t.pressed;
            widgets.active.bg_stroke = Stroke::new(1.0, t.accent);
            ui.spacing_mut().button_padding = vec2(22.0, 6.0);
            ui.add_enabled(enabled, Button::new(text).min_size(vec2(96.0, 30.0)).corner_radius(CornerRadius::same(15)))
        })
        .inner;
    let response = if enabled { response.on_hover_cursor(egui::CursorIcon::PointingHand) } else { response };
    if response.has_focus() {
        ui.painter().rect_stroke(response.rect.expand(2.0), 17.0, Stroke::new(1.5, t.focus), egui::StrokeKind::Outside);
    }
    auto.add_response(id, &response, label);
    response
}

fn empty_state(ui: &mut Ui, icon: Icon, text: &str, t: Tokens) {
    egui::Frame::new().fill(t.control_surface).corner_radius(8).inner_margin(24).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.vertical_centered(|ui| {
            ui.add_space(10.0);
            let (symbol, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
            icons::paint(ui.painter(), symbol, icon, t.text_dim);
            ui.add_space(8.0);
            ui.label(RichText::new(text).font(Tokens::ui(14.0)).color(t.text_dim));
            ui.add_space(10.0);
        });
    });
}

fn invoke(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: Value) {
    app.projects.action_error = crate::menus::invoke(app, ctx, id, params).err();
    if let Some(error) = &app.projects.action_error {
        announce(ctx, error);
    }
}

fn matches_query(entry: &Entry, query: &str, filter_by: FilterBy) -> bool {
    if query.is_empty() {
        return true;
    }
    match filter_by {
        FilterBy::Name => entry.name.to_lowercase().contains(query),
        FilterBy::Folder => entry.folder.to_lowercase().contains(query),
        FilterBy::All => entry.name.to_lowercase().contains(query) || entry.folder.to_lowercase().contains(query),
    }
}

fn sort_indices(indices: &mut [usize], entries: &[Entry], sort_by: SortBy, desc: bool) {
    indices.sort_by(|&a, &b| {
        let ea = &entries[a];
        let eb = &entries[b];
        let ord = match sort_by {
            SortBy::DateModified => ea.modified.cmp(&eb.modified).then_with(|| ea.name.to_lowercase().cmp(&eb.name.to_lowercase())),
            SortBy::Name => ea.name.to_lowercase().cmp(&eb.name.to_lowercase()).then_with(|| ea.modified.cmp(&eb.modified)),
        };
        if desc { ord.reverse() } else { ord }
    });
}

fn direct_child_folder(candidate: &str, parent: &str) -> bool {
    if parent.is_empty() {
        !candidate.contains('/') && !candidate.contains('\\')
    } else if let Some(rest) = candidate.strip_prefix(parent).and_then(|r| r.strip_prefix('/').or_else(|| r.strip_prefix('\\'))) {
        !rest.is_empty() && !rest.contains('/') && !rest.contains('\\')
    } else {
        false
    }
}

fn format_resolution_timelines(width: Option<u32>, height: Option<u32>, timelines: Option<u32>) -> String {
    let (w, h) = (width.unwrap_or(1920), height.unwrap_or(1080));
    let n = timelines.unwrap_or(0);
    if n == 1 { tlf!("{w} x {h} - 1 Timeline", w = w, h = h) } else { tlf!("{w} x {h} - {n} Timelines", w = w, h = h, n = n) }
}

fn format_modified(time: Option<SystemTime>) -> String {
    time.map_or_else(|| tl!("Unavailable").to_string(), filmcraft_engine::project_library::format_modified)
}

fn paint_centered_line(painter: &egui::Painter, text: &str, font: egui::FontId, color: Color32, center_x: f32, top_y: f32, max_width: f32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap.max_width = max_width.max(1.0);
    job.wrap.max_rows = 1;
    let galley = painter.layout_job(job);
    painter.galley(pos2(center_x - galley.size().x / 2.0, top_y), galley, color);
}

fn paint_left_line(painter: &egui::Painter, text: &str, font: egui::FontId, color: Color32, left_x: f32, center_y: f32, max_width: f32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap.max_width = max_width.max(1.0);
    job.wrap.max_rows = 1;
    let galley = painter.layout_job(job);
    painter.galley(pos2(left_x, center_y - galley.size().y / 2.0), galley, color);
}

fn paint_cover_texture(painter: &egui::Painter, rect: Rect, tex: &egui::TextureHandle, rounding: f32) {
    let [tw, th] = tex.size();
    let tex_aspect = tw.max(1) as f32 / th.max(1) as f32;
    let rect_aspect = rect.width().max(1.0) / rect.height().max(1.0);
    let uv = if tex_aspect > rect_aspect {
        let keep = rect_aspect / tex_aspect;
        let pad = (1.0 - keep) * 0.5;
        Rect::from_min_max(pos2(pad, 0.0), pos2(1.0 - pad, 1.0))
    } else {
        let keep = tex_aspect / rect_aspect;
        let pad = (1.0 - keep) * 0.5;
        Rect::from_min_max(pos2(0.0, pad), pos2(1.0, 1.0 - pad))
    };
    painter.add(egui::Shape::Rect(egui::epaint::RectShape::filled(rect, rounding, Color32::WHITE).with_texture(tex.id(), uv)));
}

fn ensure_thumb(cache: &mut HashMap<String, CachedThumb>, ctx: &egui::Context, thumb_path: &str) {
    let modified = std::fs::metadata(thumb_path).and_then(|m| m.modified()).ok();
    if cache.get(thumb_path).is_some_and(|entry| entry.modified == modified) {
        return;
    }
    let texture = std::fs::read(thumb_path).ok().and_then(|bytes| image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).ok()).map(|img| {
        let rgba = img.to_rgba8();
        let color = egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
        ctx.load_texture(format!("project-thumb-{thumb_path}"), color, egui::TextureOptions::LINEAR)
    });
    cache.insert(thumb_path.to_owned(), CachedThumb { modified, texture });
}
