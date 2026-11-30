//! Import mode (header "Import", also Home), laid out as a start screen. A rail at the reading start holds the
//! app's mark and name, the places (Projects, Open Project…, Settings) and the community links. Beside it, "What
//! will you create?": a large New Project card with one-click formats and the demo project; then "Your projects"
//! (search, order, cards or rows, Continue and Remove); then the sources to add media from.

use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use serde_json::json;

use crate::FilmcraftApp;
use crate::theme::Tokens;

/// The rail's width, and the room inside its edges and between its sections.
const RAIL_W: f32 = 240.0;
const PAD: f32 = 24.0;

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    ui.painter().rect_filled(rect, t.radius, t.panel_bg);
    let rail = Rect::from_min_size(rect.min, vec2(RAIL_W.min(rect.width() * 0.4), rect.height()));
    ui.painter().rect_filled(rail, egui::CornerRadius { nw: t.radius as u8, sw: t.radius as u8, ne: 0, se: 0 }, t.tl_header_bg);
    ui.painter().vline(rail.max.x, rail.y_range(), Stroke::new(1.0, t.separator));
    rail_body(app, ui, rail);
    let main = Rect::from_min_max(pos2(rail.max.x + 2.0 * PAD, rect.min.y + PAD), pos2(rect.max.x - 2.0 * PAD, rect.max.y - PAD));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(main).id_salt("home-main"));
    egui::ScrollArea::vertical().id_salt("home-scroll").auto_shrink([false, false]).show(&mut child, |ui| {
        let width = ui.available_width();
        let top = ui.cursor().min;
        let mut y = top.y;
        y = create_row(app, ui, pos2(top.x, y), width);
        if !app.session.recovery_candidates().is_empty() {
            y = recovery(app, ui, pos2(top.x, y + 28.0), width);
        }
        y = projects(app, ui, pos2(top.x, y + 28.0), width);
        y = sources(app, ui, pos2(top.x, y + 28.0), width);
        ui.allocate_rect(Rect::from_min_max(top, pos2(top.x + width, y + PAD)), Sense::hover());
    });
    new_project_window(app, ui);
}

// ---- the rail

/// The rail: the app's mark, name and version, the places, and the community links at its foot.
fn rail_body(app: &mut FilmcraftApp, ui: &mut egui::Ui, rail: Rect) {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    let x = rail.min.x + 18.0;
    let w = (rail.width() - 36.0).max(0.0);
    // The mark: a rounded accent tile with a film frame.
    let mark = Rect::from_min_size(pos2(x, rail.min.y + 22.0), vec2(40.0, 40.0));
    ui.painter().rect_filled(mark, 10.0, t.accent);
    crate::icons::paint(ui.painter(), mark.shrink(9.0), crate::icons::Icon::Film, Color32::WHITE);
    ui.painter().text(pos2(mark.max.x + 10.0, mark.center().y - 8.0), Align2::LEFT_CENTER, "FilmCraft", Tokens::semibold(17.0), t.text);
    ui.painter().text(
        pos2(mark.max.x + 10.0, mark.center().y + 11.0),
        Align2::LEFT_CENTER,
        format!("v{}", env!("CARGO_PKG_VERSION")),
        Tokens::ui(11.0),
        t.text_faint,
    );
    // The places.
    let count = app.session.prefs.general.recent_projects.len();
    let places: [(&str, &str, crate::icons::Icon, Option<usize>); 3] = [
        (tl!("Projects"), "projects", crate::icons::Icon::Folder, Some(count)),
        (tl!("Open Project…"), "file.open", crate::icons::Icon::Import, None),
        (tl!("Settings"), "app.settings", crate::icons::Icon::Gear, None),
    ];
    for (i, (label, id, icon, n)) in places.into_iter().enumerate() {
        let r = Rect::from_min_size(pos2(x, rail.min.y + 86.0 + i as f32 * 38.0), vec2(w, 34.0));
        let resp = ui.interact(r, egui::Id::unique(("home-place", id)), Sense::click());
        // Open Project… keeps the id it had as a button.
        let auto = if id == "file.open" { "home.file.open".to_string() } else { format!("home.nav.{id}") };
        app.auto.add(&auto, r, label);
        let on = id == "projects";
        let fill = if on {
            t.accent.gamma_multiply(0.22)
        } else if resp.hovered() {
            t.hover
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(r, 7.0, fill);
        let fg = if on { t.text } else { t.text_dim };
        crate::icons::paint(ui.painter(), Rect::from_center_size(pos2(r.min.x + 18.0, r.center().y), vec2(16.0, 16.0)), icon, if on { t.accent } else { fg });
        ui.painter().text(pos2(r.min.x + 36.0, r.center().y), Align2::LEFT_CENTER, label, Tokens::ui(13.0), fg);
        if let Some(n) = n {
            ui.painter().text(pos2(r.max.x - 10.0, r.center().y), Align2::RIGHT_CENTER, n.to_string(), Tokens::ui(11.5), t.text_faint);
        }
        if resp.clicked() && id != "projects" {
            let _ = crate::menus::invoke(app, &ctx, id, json!({}));
        }
    }
    language_picker(app, ui, Rect::from_min_size(pos2(x, rail.min.y + 86.0 + 3.0 * 38.0 + 8.0), vec2(w, 34.0)));
    community(app, ui, rail);
}

/// The interface language under Settings: the current language's own name, and on a click every
/// language the app speaks, each switched by its `app.language.*` command.
fn language_picker(app: &mut FilmcraftApp, ui: &mut egui::Ui, r: Rect) {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    let current = crate::i18n::current().name();
    let label = tl!("Language");
    let resp = ui.interact(r, egui::Id::unique("home-language"), Sense::click()).on_hover_text(tl!("Interface Language"));
    app.auto.add("home.nav.language", r, label);
    ui.painter().rect_filled(r, 7.0, if resp.hovered() { t.hover } else { Color32::TRANSPARENT });
    crate::icons::paint(ui.painter(), Rect::from_center_size(pos2(r.min.x + 18.0, r.center().y), vec2(16.0, 16.0)), crate::icons::Icon::Globe, t.text_dim);
    ui.painter().text(pos2(r.min.x + 36.0, r.center().y), Align2::LEFT_CENTER, label, Tokens::ui(13.0), t.text_dim);
    ui.painter().text(pos2(r.max.x - 10.0, r.center().y), Align2::RIGHT_CENTER, current, Tokens::ui(11.5), t.accent);
    let mut picked = None;
    egui::Popup::menu(&resp).show(|ui| {
        for cmd in crate::menus::UI_COMMANDS.iter().filter(|c| c.id.starts_with("app.language.")) {
            let item = ui.selectable_label(cmd.label == current, cmd.label);
            app.auto.add(&format!("home.language.{}", cmd.id.trim_start_matches("app.language.")), item.rect, cmd.label);
            if item.clicked() {
                picked = Some(cmd.id);
            }
        }
    });
    if let Some(id) = picked
        && let Err(e) = crate::menus::invoke(app, &ctx, id, json!({}))
    {
        app.ui.status = e;
    }
}

/// The ArtCraft wordmark and the community links, one per row at the rail's foot.
fn community(app: &mut FilmcraftApp, ui: &mut egui::Ui, rail: Rect) {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    let links: Vec<_> = crate::links::ALL.iter().take(4).collect();
    let row_h = 30.0;
    let x = rail.min.x + 18.0;
    let w = (rail.width() - 36.0).max(0.0);
    let top = rail.max.y - PAD - links.len() as f32 * row_h - 28.0;
    // ArtCraft wordmark (first-party trademark, docs/brand/), then the section title.
    let logo = crate::brand::paint_wordmark(ui, pos2(x, top + 10.0), 12.0, app.ui.dark);
    let tx = logo.map_or(x, |r| r.max.x + 8.0);
    ui.painter().text(pos2(tx, top + 10.0), Align2::LEFT_CENTER, tl!("Community"), Tokens::semibold(12.0), t.text_dim);
    for (i, (id, label, url)) in links.into_iter().enumerate() {
        let primary = i == 0;
        let label = if primary { tl!("Join us on Discord") } else { crate::i18n::t(label) };
        let r = Rect::from_min_size(pos2(x - 6.0, top + 26.0 + i as f32 * row_h), vec2(w + 12.0, row_h - 2.0));
        let resp = ui.interact(r, egui::Id::unique(("imp-link", *id)), Sense::click()).on_hover_text(*url);
        app.auto.add(&format!("import.link.{}", id.trim_start_matches("help.")), r, label);
        if resp.hovered() {
            ui.painter().rect_filled(r, 6.0, t.hover);
        }
        let fg = if primary { t.accent } else { t.text_dim };
        let icon = [crate::icons::Icon::Chat, crate::icons::Icon::Globe, crate::icons::Icon::Globe, crate::icons::Icon::Code][i];
        crate::icons::paint(ui.painter(), Rect::from_center_size(pos2(r.min.x + 16.0, r.center().y), vec2(14.0, 14.0)), icon, fg);
        ui.painter().with_clip_rect(r).text(pos2(r.min.x + 32.0, r.center().y), Align2::LEFT_CENTER, label, Tokens::ui(12.0), fg);
        if resp.clicked() {
            crate::links::open(app, &ctx, url);
        }
    }
}

// ---- "What will you create?"

/// The aspect shapes New Project offers, wide to high, with the name shown for each.
const ASPECTS: &[(&str, u32, u32)] = &[("16:9", 16, 9), ("9:16", 9, 16), ("1:1", 1, 1), ("4:5", 4, 5), ("21:9", 21, 9)];

/// The size of a template tile on the New Project card.
const TILE: egui::Vec2 = egui::vec2(62.0, 62.0);

/// The title, a large New Project card with one-click formats, and the demo project card. Returns where it ends.
fn create_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, at: egui::Pos2, width: f32) -> f32 {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    let title = if app.ui.start_screen { tl!("What will you create?") } else { tl!("Home") };
    ui.painter().text(at + vec2(0.0, 16.0), Align2::LEFT_CENTER, title, Tokens::semibold(26.0), t.text);
    let top = at.y + 44.0;
    let h = 150.0;
    let big_w = (width * 0.6).max(320.0).min(width);
    let big = Rect::from_min_size(pos2(at.x, top), vec2(big_w, h));
    let resp = ui.interact(big, egui::Id::unique("home-new-card"), Sense::click());
    app.auto.add("home.file.newProject", big, "New Project");
    // lit by where the pointer is, so passing over the format pills on it does not flick its colour
    let over = ui.ctx().pointer_hover_pos().is_some_and(|p| big.contains(p) && ui.clip_rect().contains(p));
    let fill = if over { t.accent_hover } else { t.accent };
    ui.painter().rect_filled(big, 12.0, fill);
    // A timeline drawn faintly in the card's end, as the card's picture, when the format tiles leave room.
    let tiles_w = (ASPECTS.len() + 1) as f32 * (TILE.x + 8.0) + 20.0;
    let art = Rect::from_min_max(pos2(big.max.x - big.width() * 0.36, big.min.y + 22.0), pos2(big.max.x - 20.0, big.min.y + 92.0));
    if art.min.x > big.min.x + tiles_w {
        for (row, (start, end)) in [(0.0, 0.62), (0.18, 0.95), (0.05, 0.48)].into_iter().enumerate() {
            let y = art.min.y + row as f32 * 22.0;
            let r = Rect::from_min_max(pos2(art.min.x + art.width() * start, y), pos2(art.min.x + art.width() * end, y + 14.0));
            ui.painter().rect_filled(r, 4.0, Color32::from_white_alpha(46));
        }
        ui.painter().vline(art.min.x + art.width() * 0.4, art.min.y - 6.0..=art.max.y + 4.0, Stroke::new(2.0, Color32::from_white_alpha(150)));
    }
    crate::icons::paint(ui.painter(), Rect::from_min_size(big.min + vec2(20.0, 20.0), vec2(22.0, 22.0)), crate::icons::Icon::Plus, Color32::WHITE);
    ui.painter().text(big.min + vec2(52.0, 31.0), Align2::LEFT_CENTER, tl!("New Project"), Tokens::semibold(18.0), Color32::WHITE);
    ui.painter().text(
        big.min + vec2(20.0, 62.0),
        Align2::LEFT_CENTER,
        tl!("Edit, trim and export your video"),
        Tokens::ui(13.0),
        Color32::from_white_alpha(215),
    );
    // One-click templates at the card's foot: a tile per format that draws its frame's shape, its
    // frame size on hover; each opens New Project on that shape (4K: 16:9 at 2160p).
    let mut x = big.min.x + 20.0;
    let y0 = big.max.y - TILE.y - 12.0;
    let mut picked = None;
    let tiles =
        ASPECTS.iter().enumerate().map(|(i, (name, aw, ah))| (name.to_string(), *aw, *ah, i, 1usize)).chain(std::iter::once(("4K".to_string(), 16, 9, 0, 3)));
    for (name, aw, ah, aspect, resolution) in tiles {
        let r = Rect::from_min_size(pos2(x, y0), TILE);
        if r.max.x > big.max.x - 12.0 {
            break;
        }
        x = r.max.x + 8.0;
        let (w, h) = frame_size(aspect, resolution);
        let id = if resolution == 3 { "4k".to_string() } else { aspect.to_string() };
        let tile = ui.interact(r, egui::Id::unique(("home-aspect", id)), Sense::click()).on_hover_text(format!("{w} × {h}"));
        app.auto.add(&format!("home.format.{name}"), r, &name);
        let lit = ui.ctx().pointer_hover_pos().is_some_and(|p| r.contains(p) && ui.clip_rect().contains(p));
        ui.painter().rect_filled(r, 10.0, Color32::from_white_alpha(if lit { 64 } else { 34 }));
        ui.painter().rect_stroke(r, 10.0, Stroke::new(1.0, Color32::from_white_alpha(if lit { 120 } else { 60 })), StrokeKind::Inside);
        // the frame's shape, fitted into the tile's upper part
        let room = Rect::from_min_max(r.min + vec2(8.0, 7.0), pos2(r.max.x - 8.0, r.max.y - 20.0));
        let k = (room.width() / aw as f32).min(room.height() / ah as f32);
        let frame = Rect::from_center_size(room.center(), vec2(aw as f32 * k, ah as f32 * k));
        ui.painter().rect_filled(frame, 3.0, Color32::from_white_alpha(if lit { 70 } else { 40 }));
        ui.painter().rect_stroke(frame, 3.0, Stroke::new(1.5, Color32::WHITE), StrokeKind::Inside);
        if resolution == 3 {
            ui.painter().text(frame.center(), Align2::CENTER_CENTER, "4K", Tokens::semibold(10.0), Color32::WHITE);
        }
        ui.painter().text(pos2(r.center().x, r.max.y - 10.0), Align2::CENTER_CENTER, &name, Tokens::semibold(11.5), Color32::WHITE);
        if tile.clicked() {
            picked = Some(NewProjectDraft { aspect, resolution, ..NewProjectDraft::default() });
        }
    }
    if let Some(draft) = picked {
        app.ui.new_project = Some(draft);
    } else if resp.clicked() {
        app.ui.new_project = Some(NewProjectDraft::default());
    }
    // The demo project beside it.
    if width - big_w > 200.0 {
        let demo = Rect::from_min_max(pos2(big.max.x + 16.0, top), pos2(at.x + width, top + h));
        let resp = ui.interact(demo, egui::Id::unique("home-demo-card"), Sense::click());
        app.auto.add("import.file.openDemoProject", demo, "Demo project");
        ui.painter().rect_filled(demo, 12.0, if resp.hovered() { t.hover } else { t.tl_header_bg });
        ui.painter().rect_stroke(demo, 12.0, Stroke::new(1.0, t.separator), StrokeKind::Inside);
        crate::icons::paint(ui.painter(), Rect::from_min_size(demo.min + vec2(20.0, 20.0), vec2(22.0, 22.0)), crate::icons::Icon::Sequence, t.accent);
        ui.painter().text(demo.min + vec2(52.0, 31.0), Align2::LEFT_CENTER, tl!("Demo project"), Tokens::semibold(16.0), t.text);
        let sub = ui.painter().layout(tl!("A cut sequence with transitions, effects and music").to_string(), Tokens::ui(12.5), t.text_dim, demo.width() - 40.0);
        ui.painter().galley(demo.min + vec2(20.0, 52.0), sub, t.text_dim);
        if resp.clicked() {
            let _ = crate::menus::invoke(app, &ctx, "file.openDemoProject", json!({}));
            app.ui.mode = crate::state::Mode::Edit;
        }
    }
    top + h
}

// ---- unsaved changes to recover

/// "Recover Unsaved Changes": one row per session that left unsaved changes behind (closed, or quit
/// unexpectedly), with when they were last kept and Recover, which opens them (`file.recover {id}`)
/// and goes to editing. Shown only while there is something to recover. Returns where it ends.
fn recovery(app: &mut FilmcraftApp, ui: &mut egui::Ui, at: egui::Pos2, width: f32) -> f32 {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    ui.painter().text(at + vec2(0.0, 14.0), Align2::LEFT_CENTER, tl!("Recover Unsaved Changes"), Tokens::semibold(18.0), t.text);
    let candidates = app.session.recovery_candidates().to_vec();
    let (row_h, gap) = (58.0, 10.0);
    let top = at.y + 40.0;
    let mut chosen = None;
    for (i, c) in candidates.iter().enumerate() {
        let r = Rect::from_min_size(pos2(at.x, top + i as f32 * (row_h + gap)), vec2(width, row_h));
        crate::metal::plate(ui.painter(), r, 10, t.tl_header_bg);
        // a lit amber bar: something is waiting
        crate::metal::lit(ui.painter(), Rect::from_min_size(pos2(r.min.x + 10.0, r.min.y + 12.0), vec2(4.0, row_h - 24.0)), 2, t.render_yellow);
        let name = c.meta.project_name.clone();
        let what = if c.meta.clean_exit {
            tlf!("FilmCraft was closed while “{name}” had unsaved changes.", name)
        } else {
            tlf!("FilmCraft quit unexpectedly while “{name}” had unsaved changes.", name)
        };
        let when = u64::try_from(c.meta.saved_unix).ok().map(|s| ago(std::time::UNIX_EPOCH + std::time::Duration::from_secs(s))).unwrap_or_default();
        // Recover, a lit key at the row's end
        let g = ui.painter().layout_no_wrap(tl!("Recover").to_string(), Tokens::semibold(12.5), Color32::WHITE);
        let b = Rect::from_min_size(pos2(r.max.x - g.size().x - 40.0, r.center().y - 15.0), vec2(g.size().x + 28.0, 30.0));
        let resp = ui.interact(b, egui::Id::unique(("home-recover", i)), Sense::click());
        app.auto.add(&format!("home.recover.{i}"), b, "Recover");
        let lit = ui.ctx().pointer_hover_pos().is_some_and(|p| b.contains(p));
        crate::metal::lit(ui.painter(), b, 8, if lit { t.accent_hover } else { t.accent });
        ui.painter().galley(b.center() - g.size() / 2.0, g, Color32::WHITE);
        let text_w = b.min.x - 12.0 - (r.min.x + 26.0);
        crate::widgets::elided_text(ui.painter(), pos2(r.min.x + 26.0, r.center().y - 9.0), Align2::LEFT_CENTER, &what, Tokens::semibold(13.0), t.text, text_w);
        crate::widgets::elided_text(ui.painter(), pos2(r.min.x + 26.0, r.center().y + 11.0), Align2::LEFT_CENTER, &when, Tokens::ui(11.5), t.text_dim, text_w);
        if resp.clicked() {
            chosen = Some(c.id.clone());
        }
    }
    if let Some(id) = chosen {
        match crate::menus::invoke(app, &ctx, "file.recover", json!({"id": id})) {
            Ok(_) => app.ui.mode = crate::state::Mode::Edit,
            Err(e) => app.ui.status = e,
        }
    }
    top + candidates.len() as f32 * (row_h + gap) - gap
}

// ---- "Your projects"

/// Home's list of projects: the search, the order and the cards / rows switch it keeps between passes.
#[derive(Clone, Debug, Default)]
struct ProjectsView {
    search: String,
    by_name: bool,
    rows: bool,
}

/// "Your projects": the recent projects as cards (or rows), with a search, an order and a switch between cards
/// and rows. A card's Continue opens it, Remove takes it off the list (the file stays on disk). Returns where it
/// ends.
fn projects(app: &mut FilmcraftApp, ui: &mut egui::Ui, at: egui::Pos2, width: f32) -> f32 {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    let view_id = egui::Id::unique("home-projects-view");
    let mut view: ProjectsView = ctx.data(|d| d.get_temp(view_id)).unwrap_or_default();
    ui.painter().text(at + vec2(0.0, 14.0), Align2::LEFT_CENTER, tl!("Your projects"), Tokens::semibold(18.0), t.text);
    // The tools at the header's end: the switch, the order and the search.
    let mut x = at.x + width;
    let tool = |ui: &mut egui::Ui, x: &mut f32, label: &str, id: &str| -> egui::Response {
        let g = ui.painter().layout_no_wrap(label.to_string(), Tokens::ui(12.0), t.text);
        let r = Rect::from_min_size(pos2(*x - g.size().x - 20.0, at.y + 2.0), vec2(g.size().x + 20.0, 26.0));
        *x = r.min.x - 6.0;
        let resp = ui.interact(r, egui::Id::unique(("home-tool", id)), Sense::click());
        ui.painter().rect_filled(r, 6.0, if resp.hovered() { t.hover } else { t.tl_header_bg });
        ui.painter().galley(r.center() - g.size() / 2.0, g, t.text);
        resp
    };
    let switch = tool(ui, &mut x, if view.rows { tl!("Cards") } else { tl!("List") }, "view");
    app.auto.add("home.projects.view", switch.rect, "Cards or list");
    if switch.clicked() {
        view.rows = !view.rows;
    }
    let order = tool(ui, &mut x, if view.by_name { tl!("Name") } else { tl!("Newest") }, "order");
    app.auto.add("home.projects.order", order.rect, "Order");
    if order.clicked() {
        view.by_name = !view.by_name;
    }
    let search_r = Rect::from_min_max(pos2((x - 200.0).max(at.x + 160.0), at.y + 2.0), pos2(x, at.y + 28.0));
    let mut search = ui.new_child(egui::UiBuilder::new().max_rect(search_r).id_salt("home-search"));
    let s = search.add(egui::TextEdit::singleline(&mut view.search).hint_text(tl!("Search projects…")).desired_width(search_r.width()));
    app.auto.add("home.projects.search", s.rect, "Search projects");

    let needle = view.search.trim().to_lowercase();
    let mut paths: Vec<(usize, String)> = app
        .session
        .prefs
        .general
        .recent_projects
        .iter()
        .cloned()
        .enumerate()
        .filter(|(_, p)| needle.is_empty() || crate::menus::recent_name(p).to_lowercase().contains(&needle))
        .collect();
    if view.by_name {
        paths.sort_by_key(|(_, p)| crate::menus::recent_name(p).to_lowercase());
    }
    let top = at.y + 44.0;
    let (mut open, mut remove) = (None, None);
    let end = if paths.is_empty() {
        let text = if app.session.prefs.general.recent_projects.is_empty() {
            tl!("No projects yet. Start a new one or open one you have.")
        } else {
            tl!("No project has that name.")
        };
        ui.painter().text(pos2(at.x, top + 18.0), Align2::LEFT_CENTER, text, Tokens::ui(13.0), t.text_faint);
        top + 40.0
    } else if view.rows {
        let row_h = 48.0;
        for (shown, (i, path)) in paths.iter().enumerate() {
            let row = Rect::from_min_size(pos2(at.x, top + shown as f32 * row_h), vec2(width, row_h));
            ui.painter().hline(row.x_range(), row.max.y - 0.5, Stroke::new(1.0, t.separator));
            if shown == 0 {
                ui.painter().hline(row.x_range(), row.min.y + 0.5, Stroke::new(1.0, t.separator));
            }
            project_entry(app, ui, row, *i, path, false, &mut open, &mut remove);
        }
        top + paths.len() as f32 * row_h
    } else {
        let (gap, min_w) = (14.0, 190.0);
        let per_row = ((width + gap) / (min_w + gap)).floor().max(1.0) as usize;
        let w = (width - (per_row as f32 - 1.0) * gap) / per_row as f32;
        let h = w * 9.0 / 16.0 + 52.0;
        for (shown, (i, path)) in paths.iter().enumerate() {
            let (col, row) = (shown % per_row, shown / per_row);
            let r = Rect::from_min_size(pos2(at.x + col as f32 * (w + gap), top + row as f32 * (h + gap)), vec2(w, h));
            project_entry(app, ui, r, *i, path, true, &mut open, &mut remove);
        }
        top + paths.len().div_ceil(per_row) as f32 * (h + gap) - gap
    };
    ctx.data_mut(|d| d.insert_temp(view_id, view));
    if let Some(path) = remove {
        let mut next = app.session.prefs.clone();
        next.general.recent_projects.retain(|p| *p != path);
        if let Err(e) = app.session.set_prefs(next) {
            app.ui.status = e.to_string();
        }
    }
    if let Some(path) = open {
        // unsaved changes: Save / Don't Save / Cancel first, asked over the project they were made in;
        // Home switches to Edit once the chosen project opens, and stays after Cancel
        if crate::panels::clip_dialogs::ask_before_open(app, &path).is_some() {
            if let Some(info) = app.ui.clip_dialog.as_mut().and_then(|d| d.info.as_object_mut()) {
                info.insert("editAfterOpen".into(), json!(true));
            }
        } else if crate::menus::invoke(app, &ctx, "file.open", json!({"path": path})).is_ok() {
            app.ui.mode = crate::state::Mode::Edit;
        }
    }
    end
}

/// One project, as a card (`card`) or a row in `r`: a click or Continue opens it, Remove takes it off the list.
/// `index` is its place in the recent list, which its automation ids carry.
#[allow(clippy::too_many_arguments)]
fn project_entry(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    r: Rect,
    index: usize,
    path: &str,
    card: bool,
    open: &mut Option<String>,
    remove: &mut Option<String>,
) {
    let t = app.tokens;
    let name = crate::menus::recent_name(path);
    let resp = ui.interact(r, egui::Id::unique(("imp-recent", index)), Sense::click()).on_hover_text(path);
    app.auto.add(&format!("import.recent.{index}"), r, &name);
    let when = std::fs::metadata(path).and_then(|m| m.modified()).ok().map(ago);
    let folder = std::path::Path::new(path).parent().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    // Whether the pointer is over the entry, by its position: Continue and Remove sit on a layer
    // above the card, so the card's own hover drops while the pointer is on them; deciding by that
    // hid the buttons, which gave the hover back, which showed them again, flickering.
    let inside = ui.ctx().pointer_hover_pos().is_some_and(|p| r.contains(p) && ui.clip_rect().contains(p));
    let text_end;
    if card {
        ui.painter().rect_filled(r, 10.0, if inside { t.hover } else { t.tl_header_bg });
        ui.painter().rect_stroke(r, 10.0, Stroke::new(1.0, t.separator), StrokeKind::Inside);
        // The picture: the project's colour band with a timeline mark (FilmCraft keeps no thumbnail of a project).
        let pic = Rect::from_min_size(r.min, vec2(r.width(), r.height() - 52.0));
        let hue = name.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(u32::from(b)));
        let base = Color32::from_rgb(40 + (hue % 60) as u8, 60 + ((hue / 7) % 70) as u8, 110 + ((hue / 13) % 90) as u8);
        ui.painter().rect_filled(pic, egui::CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 }, base);
        crate::icons::paint(ui.painter(), Rect::from_center_size(pic.center(), vec2(30.0, 30.0)), crate::icons::Icon::Film, Color32::from_white_alpha(170));
        text_end = r.max.x - 10.0;
        let p = ui.painter().with_clip_rect(Rect::from_min_max(pos2(r.min.x, pic.max.y), pos2(text_end, r.max.y)));
        p.text(pos2(r.min.x + 12.0, pic.max.y + 16.0), Align2::LEFT_CENTER, &name, Tokens::semibold(13.0), t.text);
        p.text(pos2(r.min.x + 12.0, pic.max.y + 35.0), Align2::LEFT_CENTER, when.clone().unwrap_or_default(), Tokens::ui(11.0), t.text_faint);
        // Continue and Remove show over the picture under the pointer.
        if inside {
            entry_buttons(app, ui, pos2(pic.max.x - 8.0, pic.min.y + 8.0), index, path, open, remove);
        }
    } else {
        if inside {
            ui.painter().rect_filled(r.shrink2(vec2(0.0, 1.0)), 0.0, t.hover);
        }
        let x = entry_buttons(app, ui, pos2(r.max.x - 8.0, r.center().y - 13.0), index, path, open, remove);
        text_end = x;
        let p = ui.painter().with_clip_rect(Rect::from_min_max(r.min, pos2(text_end, r.max.y)));
        crate::icons::paint(&p, Rect::from_center_size(pos2(r.min.x + 18.0, r.center().y), vec2(18.0, 18.0)), crate::icons::Icon::Film, t.accent);
        p.text(pos2(r.min.x + 42.0, r.center().y - 9.0), Align2::LEFT_CENTER, &name, Tokens::semibold(13.0), t.text);
        let meta = match &when {
            Some(w) => format!("{w} · {folder}"),
            None => folder,
        };
        p.text(pos2(r.min.x + 42.0, r.center().y + 10.0), Align2::LEFT_CENTER, meta, Tokens::ui(11.0), t.text_faint);
    }
    if resp.clicked() && open.is_none() && remove.is_none() {
        *open = Some(path.to_string());
    }
}

/// Remove, then Continue, laid out leftward from `end` (the top-right corner). Returns their left edge.
fn entry_buttons(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    end: egui::Pos2,
    index: usize,
    path: &str,
    open: &mut Option<String>,
    remove: &mut Option<String>,
) -> f32 {
    let t = app.tokens;
    let mut x = end.x;
    for (label, id, primary) in [(tl!("Remove"), "remove", false), (tl!("Continue"), "open", true)] {
        let g = ui.painter().layout_no_wrap(label.to_string(), Tokens::ui(12.0), t.text);
        let r = Rect::from_min_size(pos2(x - g.size().x - 18.0, end.y), vec2(g.size().x + 18.0, 26.0));
        x = r.min.x - 6.0;
        // Above the card's own click.
        let b = egui::Area::new(egui::Id::unique(("home-entry", id, index)))
            .order(egui::Order::Middle)
            .fixed_pos(r.min)
            .show(ui.ctx(), |ui| ui.allocate_rect(Rect::from_min_size(r.min, r.size()), Sense::click()))
            .inner;
        let auto = if primary { format!("import.continue.{index}") } else { format!("import.remove.{index}") };
        app.auto.add(&auto, r, label);
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::unique(("home-entry-paint", index))));
        let (fill, fg) = if primary {
            (if b.hovered() { t.accent_hover } else { t.accent }, Color32::WHITE)
        } else {
            (if b.hovered() { t.hover } else { t.panel_bg }, t.text)
        };
        painter.rect_filled(r, 6.0, fill);
        if !primary {
            painter.rect_stroke(r, 6.0, Stroke::new(1.0, t.separator), StrokeKind::Inside);
        }
        painter.galley(r.center() - g.size() / 2.0, g, fg);
        if b.clicked() {
            if primary {
                *open = Some(path.to_string());
            } else {
                *remove = Some(path.to_string());
            }
        }
    }
    x
}

/// How long ago `time` was, in words.
fn ago(time: std::time::SystemTime) -> String {
    let secs = std::time::SystemTime::now().duration_since(time).map_or(0, |d| d.as_secs());
    match secs {
        0..60 => tl!("just now").to_string(),
        60..3600 => tlf!("{n} min ago", n = secs / 60),
        3600..86_400 => tlf!("{n} h ago", n = secs / 3600),
        _ => tlf!("{n} days ago", n = secs / 86_400),
    }
}

// ---- the sources

/// "Add media": the sources to add media from, as compact cards in a row. Returns where it ends.
fn sources(app: &mut FilmcraftApp, ui: &mut egui::Ui, at: egui::Pos2, width: f32) -> f32 {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    ui.painter().text(at + vec2(0.0, 14.0), Align2::LEFT_CENTER, tl!("Add media"), Tokens::semibold(18.0), t.text);
    let cards = [
        (tl!("Browse files…"), "file.import", tl!("Movies, audio and stills from disk"), crate::icons::Icon::Folder),
        (tl!("Demo footage"), "file.importDemoFootage", tl!("Six procedural 1080p clips with sound"), crate::icons::Icon::Film),
        (tl!("Bars and Tone"), "file.newBarsAndTone", tl!("SMPTE HD bars with 1 kHz reference tone"), crate::icons::Icon::Grid),
    ];
    let (gap, h) = (14.0, 72.0);
    let per_row = ((width + gap) / (240.0 + gap)).floor().clamp(1.0, 3.0) as usize;
    let w = (width - (per_row as f32 - 1.0) * gap) / per_row as f32;
    let top = at.y + 40.0;
    for (i, (title, cmd, sub, icon)) in cards.into_iter().enumerate() {
        let (col, row) = (i % per_row, i / per_row);
        let r = Rect::from_min_size(pos2(at.x + col as f32 * (w + gap), top + row as f32 * (h + gap)), vec2(w, h));
        let resp = ui.interact(r, egui::Id::unique(("imp", cmd)), Sense::click());
        app.auto.add(&format!("import.{cmd}"), r, title);
        ui.painter().rect_filled(r, 10.0, if resp.hovered() { t.hover } else { t.tl_header_bg });
        ui.painter().rect_stroke(r, 10.0, Stroke::new(1.0, if resp.hovered() { t.accent } else { t.separator }), StrokeKind::Inside);
        let well = Rect::from_min_size(pos2(r.min.x + 14.0, r.center().y - 20.0), vec2(40.0, 40.0));
        ui.painter().rect_filled(well, 9.0, t.panel_bg);
        crate::icons::paint(ui.painter(), well.shrink(10.0), icon, t.accent);
        let p = ui.painter().with_clip_rect(r.shrink(6.0));
        p.text(pos2(well.max.x + 12.0, r.center().y - 9.0), Align2::LEFT_CENTER, title, Tokens::semibold(13.5), t.text);
        p.text(pos2(well.max.x + 12.0, r.center().y + 11.0), Align2::LEFT_CENTER, sub, Tokens::ui(11.5), t.text_dim);
        if resp.clicked() {
            let _ = crate::menus::invoke(app, &ctx, cmd, json!({}));
            app.ui.mode = crate::state::Mode::Edit;
        }
    }
    top + cards_rows(3, per_row) as f32 * (h + gap) - gap
}

fn cards_rows(n: usize, per_row: usize) -> usize {
    n.div_ceil(per_row.max(1))
}

// ---- New Project

/// The resolutions New Project offers, by the frame's short side: (name, short side).
const RESOLUTIONS: &[(&str, u32)] =
    &[("HD 720p", 720), ("Full HD 1080p", 1080), ("QHD 1440p", 1440), ("4K UHD", 2160), ("6K", 3456), ("8K UHD", 4320), ("12K", 6480)];

/// The frame rates New Project offers.
const RATES: &[f64] = &[23.976, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0, 120.0];

/// The frame size of `aspect` at `resolution`: the short side is the resolution's, the long side follows the
/// shape, both even.
pub fn frame_size(aspect: usize, resolution: usize) -> (u32, u32) {
    let (_, aw, ah) = ASPECTS.get(aspect).copied().unwrap_or(ASPECTS[0]);
    let short = RESOLUTIONS.get(resolution).map_or(1080, |r| r.1);
    let even = |v: u64| u32::try_from((v / 2) * 2).unwrap_or(u32::MAX);
    if aw >= ah { (even(u64::from(short) * u64::from(aw) / u64::from(ah)), short) } else { (short, even(u64::from(short) * u64::from(ah) / u64::from(aw))) }
}

/// The New Project window's choices before Create.
#[derive(Clone, Debug)]
pub struct NewProjectDraft {
    pub name: String,
    /// Index into the shapes (16:9, 9:16, 1:1, 4:5, 21:9).
    pub aspect: usize,
    /// Index into the resolutions (720p to 12K).
    pub resolution: usize,
    /// Index into the frame rates.
    pub rate: usize,
    pub video: u32,
    pub audio: u32,
}

impl Default for NewProjectDraft {
    fn default() -> Self {
        NewProjectDraft { name: tl!("Untitled Project").to_string(), aspect: 0, resolution: 1, rate: 4, video: 3, audio: 3 }
    }
}

/// New Project: its name, its shape (drawn as cards), its resolution up to 12K, its frame rate and its track
/// counts. Create makes the project and its first sequence and goes to editing; Cancel and Escape leave Home as
/// it was.
fn new_project_window(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let Some(mut draft) = app.ui.new_project.clone() else { return };
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    let (mut create, mut cancel) = (false, false);
    let modal = egui::Modal::new(egui::Id::unique("new-project-window")).show(&ctx, |ui| {
        ui.set_width(520.0);
        ui.label(egui::RichText::new(tl!("New Project")).font(Tokens::semibold(19.0)).color(t.text));
        ui.add_space(14.0);
        ui.label(egui::RichText::new(tl!("Name")).color(t.text_dim));
        let name = ui.add(egui::TextEdit::singleline(&mut draft.name).desired_width(f32::INFINITY).margin(egui::Margin::symmetric(8, 6)));
        app.auto.add("home.newProject.name", name.rect, "Name");
        ui.add_space(14.0);
        ui.label(egui::RichText::new(tl!("Shape")).color(t.text_dim));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            for (i, (label, aw, ah)) in ASPECTS.iter().enumerate() {
                let (r, resp) = ui.allocate_exact_size(vec2(92.0, 78.0), Sense::click());
                app.auto.add(&format!("home.newProject.aspect.{i}"), r, label);
                let on = draft.aspect == i;
                ui.painter().rect_filled(r, 9.0, if resp.hovered() { t.hover } else { t.tl_header_bg });
                ui.painter().rect_stroke(r, 9.0, Stroke::new(if on { 2.0 } else { 1.0 }, if on { t.accent } else { t.separator }), StrokeKind::Inside);
                // The shape itself, to scale within a 40 pt box.
                let s = 40.0 / (*aw.max(ah) as f32);
                let shape = Rect::from_center_size(pos2(r.center().x, r.min.y + 30.0), vec2(*aw as f32 * s, *ah as f32 * s));
                ui.painter().rect_stroke(shape, 3.0, Stroke::new(1.5, if on { t.accent } else { t.text_dim }), StrokeKind::Inside);
                ui.painter().text(
                    pos2(r.center().x, r.max.y - 13.0),
                    Align2::CENTER_CENTER,
                    *label,
                    Tokens::semibold(12.0),
                    if on { t.text } else { t.text_dim },
                );
                if resp.clicked() {
                    draft.aspect = i;
                }
            }
        });
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(egui::RichText::new(tl!("Resolution")).color(t.text_dim));
                let (w, h) = frame_size(draft.aspect, draft.resolution);
                let shown = format!("{} · {w}×{h}", RESOLUTIONS[draft.resolution.min(RESOLUTIONS.len() - 1)].0);
                let (r, _) = ui.allocate_exact_size(vec2(240.0, 24.0), Sense::hover());
                let resp = crate::widgets::dropdown_text(ui, r, &shown, &t, egui::Id::unique("new-project-resolution"));
                egui::Popup::menu(&resp).show(|ui| {
                    for (i, (name, _)) in RESOLUTIONS.iter().enumerate() {
                        let (w, h) = frame_size(draft.aspect, i);
                        ui.selectable_value(&mut draft.resolution, i, format!("{name} · {w}×{h}"));
                    }
                });
                app.auto.add("home.newProject.resolution", r, "Resolution");
            });
            ui.add_space(12.0);
            ui.vertical(|ui| {
                ui.label(egui::RichText::new(tl!("Frame rate")).color(t.text_dim));
                let (r, _) = ui.allocate_exact_size(vec2(140.0, 24.0), Sense::hover());
                let shown = format!("{} fps", RATES[draft.rate.min(RATES.len() - 1)]);
                let resp = crate::widgets::dropdown_text(ui, r, &shown, &t, egui::Id::unique("new-project-rate"));
                egui::Popup::menu(&resp).show(|ui| {
                    for (i, rate) in RATES.iter().enumerate() {
                        ui.selectable_value(&mut draft.rate, i, format!("{rate} fps"));
                    }
                });
                app.auto.add("home.newProject.rate", r, "Frame rate");
            });
        });
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(tl!("Video tracks")).color(t.text_dim));
            let v = ui.add(egui::DragValue::new(&mut draft.video).range(1..=99));
            app.auto.add("home.newProject.video", v.rect, "Video tracks");
            ui.add_space(16.0);
            ui.label(egui::RichText::new(tl!("Audio tracks")).color(t.text_dim));
            let a = ui.add(egui::DragValue::new(&mut draft.audio).range(1..=99));
            app.auto.add("home.newProject.audio", a.rect, "Audio tracks");
        });
        ui.add_space(20.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let ok = ui.add(egui::Button::new(egui::RichText::new(tl!("Create")).color(Color32::WHITE)).fill(t.accent).min_size(vec2(104.0, 32.0)));
            app.auto.add("home.newProject.create", ok.rect, "Create");
            create = ok.clicked() || (name.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            let no = ui.add(egui::Button::new(tl!("Cancel")).min_size(vec2(104.0, 32.0)));
            app.auto.add("home.newProject.cancel", no.rect, "Cancel");
            cancel = no.clicked();
        });
    });
    cancel |= modal.should_close();
    if cancel {
        app.ui.new_project = None;
        return;
    }
    if create {
        app.ui.new_project = None;
        let name = if draft.name.trim().is_empty() { tl!("Untitled Project").to_string() } else { draft.name.trim().to_string() };
        let (width, height) = frame_size(draft.aspect, draft.resolution);
        let fps = RATES.get(draft.rate).copied().unwrap_or(30.0);
        let made = crate::menus::invoke(app, &ctx, "file.newProject", json!({"name": name})).and_then(|_| {
            crate::menus::invoke(
                app,
                &ctx,
                "file.newSequence",
                json!({"name": tl!("Sequence 01"), "width": width, "height": height, "fps": fps, "video": draft.video, "audio": draft.audio}),
            )
        });
        match made {
            Ok(_) => app.ui.mode = crate::state::Mode::Edit,
            Err(e) => app.ui.status = e,
        }
        return;
    }
    app.ui.new_project = Some(draft);
}

#[cfg(test)]
mod tests {
    use super::frame_size;

    /// Each shape keeps its proportion at every resolution, the short side is the resolution's, and both sides
    /// are even, as encoders want.
    #[test]
    fn new_project_frame_sizes_follow_the_shape_and_resolution() {
        for aspect in 0..super::ASPECTS.len() {
            for resolution in 0..super::RESOLUTIONS.len() {
                let (w, h) = frame_size(aspect, resolution);
                assert_eq!(w.min(h), super::RESOLUTIONS[resolution].1, "short side");
                assert!(w % 2 == 0 && h % 2 == 0, "{w}×{h} even");
            }
        }
        assert_eq!(frame_size(0, 3), (3840, 2160), "4K UHD");
        assert_eq!(frame_size(1, 1), (1080, 1920), "vertical 1080p");
        assert_eq!(frame_size(0, 5), (7680, 4320), "8K UHD");
    }
}
