//! Home page, behind the header's house. A sidebar leads with New Project and Open Project… (as File ▸ Open Project…
//! does), the community links at its foot; beside it the page greets, offers the demo as a card, and lists the recent
//! projects. With no project open it is the launch screen; the Import tab (`panels::import_mode`) adds media to the
//! open project. With one open, its card (the Demo project card, or its row in Recent Projects) says so: a click goes
//! back into it, and the Close box in its top end corner (shown on hover or focus) or its context menu's Close closes
//! it as File ▸ Close Project does. The Demo project card's trash can, beside it in that corner, hides the card for
//! good; the demo stays in File ▸ New.

mod demo_poster;
mod recent;

use craft::behavior::{ColumnWidth, IconId, keyed};
use craft::theme::{ControlSize, Variant};
use craft::ui::buttons::{Button, IconButton};
use craft::ui::contract::Sizing;
use craft::ui::contract::{
    ActivateOn, Bind, CollectionEvent, Entry as MenuEntry, Gap, Pad, Politeness, Props as _, Show as _, ShowCollection as _, ShowContainer as _, announce,
    lead_position,
};
use craft::ui::display::{Picture, Shade, Text};
use craft::ui::layout_components::{Grid, Stack};
use craft::ui::list::{ThumbAspect, ThumbSize};
use craft::ui::menu::Menu;
use craft::ui::primitives::textures::{ThumbnailOptions, Thumbnails};
use craft::ui::primitives::{CheckerArea, IconSpec, paint_icon, paint_surround};
use craft::ui::runtime::env::Env;
use craft::ui::runtime::focus::{self, FocusTarget};
use craft::ui::runtime::open::{OpenRequest, request_open};
use craft::ui::shell::{RecentRows, RecentSort, RecentView, StartLayout, StartPlace, StartScreen};
use craft::ui::style::{DataColor, Ink, SurroundLook, TypeRole, UiTokens};
use craft::ui::tile_grid::{CardText, GridZoom, Tile, TileGrid};
use serde_json::json;

use crate::FilmcraftApp;
use recent::RecentAction;

/// A source card's picture is this many glyphs (the large thumbnail step) wide: production's cards were about 260
/// points wide, the picture the card's roomy padding in from each side.
const SOURCE_CARD_GLYPHS: f32 = 4.75;

/// A card's picture is a 16:9 frame, the shape of the Demo project's poster, so the poster fills it; the other cards
/// stand their glyph at the frame's top.
const SOURCE_CARD_ASPECT: f32 = 16.0 / 9.0;

/// A glyph card's glyph is this share of its picture's height, so it stands near the Demo project's poster in size.
const SOURCE_GLYPH_SHARE: f32 = 0.7;

/// The sidebar: the page's width of this many controls, beside the page.
const SIDEBAR_CONTROLS: f32 = 9.0;
const COLUMNS: [ColumnWidth; 2] = [ColumnWidth::Controls(SIDEBAR_CONTROLS), ColumnWidth::fill(1.0)];

/// The sidebar beside the page: New Project and Open Project… at its top. Returns the starting point pressed (its
/// command), Open Project…'s id and the bottom of the buttons. The community links at its foot are drawn after the
/// page (`community`), so Tab reaches the page before them.
fn sidebar(ui: &mut egui::Ui) -> (Option<&'static str>, Option<egui::Id>, f32) {
    let (mut start, mut open_id, mut bottom) = (None, None, ui.min_rect().top());
    Stack::new()
        .fill()
        .pad(Pad::Roomy)
        // The two starting points stand a card column's gap apart, so each reads as its own button.
        .gap(Gap::CardColumn)
        .show(ui, |ui, _| {
            // The way into a new project leads, filled with the accent; opening one from a file comes under it.
            let starts = [("file.newProject", tl!("New Project"), "new_file", Variant::PRIMARY), (OPEN, tl!("Open Project…"), "folder", Variant::SECONDARY)];
            for (cmd, title, icon, variant) in starts {
                let button =
                    Button::new(title).icon(IconSpec::svg(IconId::new(icon))).variant(variant).sizing(Sizing::FillWidth).automation_key(format!("home.{cmd}"));
                let shown = button.show(ui);
                bottom = bottom.max(shown.response.rect.bottom());
                if cmd == OPEN {
                    open_id = Some(shown.response.id);
                }
                if shown.clicked() {
                    start = Some(cmd);
                }
            }
        });
    (start, open_id, bottom)
}

/// The community links at the foot of the sidebar, whose rect is `side`: the wordmark, "Community" and the links,
/// drawn after the page so Tab reaches them last. Their height is kept from the pass before, to stand them on the
/// sidebar's foot. They never reach up over the buttons, which end at `buttons`: a window too short for both leaves
/// them out, and the Help menu still has them. Returns the link clicked.
fn community(ui: &mut egui::Ui, side: egui::Rect, buttons: f32, wordmark: &'static [u8]) -> Option<&'static str> {
    let height_id = egui::Id::unique("home.community.height");
    let pad = Env::of(ui).tokens.space.pad.roomy;
    let height: f32 = ui.ctx().data(|d| d.get_temp(height_id)).unwrap_or(0.0);
    let top = side.bottom() - pad - height;
    if top < buttons + pad {
        return None;
    }
    let rect = egui::Rect::from_min_max(egui::pos2(side.left() + pad, top), egui::pos2(side.right() - pad, side.bottom() - pad));
    let mut link = None;
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
    Stack::new().fill_width().gap(Gap::Tight).show(&mut child, |ui, _| {
        Picture::svg("ArtCraft", wordmark).show(ui);
        Text::new(tl!("Community")).shade(Shade::Muted).show(ui);
        for (i, (id, label, url)) in crate::links::ALL.iter().take(4).enumerate() {
            let text = if i == 0 { tl!("Join us on Discord") } else { crate::i18n::t(label) };
            let icon = ["chat", "globe", "globe", "code"][i];
            let button = Button::new(text)
                .icon(IconSpec::svg(IconId::new(icon)))
                .variant(Variant::GHOST)
                .size(ControlSize::Sm)
                .tooltip(*url)
                .automation_key(format!("home.link.{}", id.trim_start_matches("help.")));
            if button.show(ui).clicked() {
                link = Some(*url);
            }
        }
    });
    let drawn = child.min_rect().height();
    if (drawn - height).abs() > 0.5 {
        ui.ctx().data_mut(|d| d.insert_temp(height_id, drawn));
        ui.ctx().request_repaint();
    }
    link
}

/// The card that starts the demo project.
const DEMO: &str = "file.openDemoProject";

/// The card that opens a project file through the Open dialog.
const OPEN: &str = "file.open";

/// The Open Project… card's wait: the `document_epoch` at the card's click, and the pass Home last showed it.
const OPEN_WAIT: &str = "filmcraft.home.openProject";

/// After Open Project…, the editor shows the project the dialog opened. Kept from the card's click (holding the
/// `document_epoch` then) until a project opens or Home stops showing. The pick's answer alone doesn't end it: in the
/// browser the picked file is read after the dialog closes, and only then opens.
fn follow_open(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let id = egui::Id::unique(OPEN_WAIT);
    let Some((epoch, seen)) = ctx.data(|d| d.get_temp::<(u64, u64)>(id)) else { return };
    let pass = ctx.cumulative_pass_nr();
    // Home was away for a pass: a project opened since was not this card's.
    if seen + 1 < pass {
        ctx.data_mut(|d| d.remove::<(u64, u64)>(id));
        return;
    }
    if app.session.document_epoch != epoch && app.project_open() {
        app.ui.mode = crate::state::Mode::Edit;
        ctx.data_mut(|d| d.remove::<(u64, u64)>(id));
    } else {
        ctx.data_mut(|d| d.insert_temp(id, (epoch, pass)));
    }
}

/// Opens the Open dialog for the Open Project… card; [`follow_open`] shows the project it opens.
fn open_project(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let epoch = app.session.document_epoch;
    match crate::menus::invoke(app, ctx, OPEN, json!({})) {
        Ok(_) => {
            let pass = ctx.cumulative_pass_nr();
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique(OPEN_WAIT), (epoch, pass)));
        }
        Err(e) => app.status(e),
    }
}

/// Closes the open project as File ▸ Close Project does: the same command, so unsaved changes ask first, and Home
/// shows no project once it closes.
fn close(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if let Err(e) = crate::menus::invoke(app, ctx, "file.closeProject", json!({})) {
        app.status(e);
    }
}

/// The demo card's boxes: Close while the demo is open, and the trash can that hides the card.
const CLOSE_DEMO: &str = "home.close";
const HIDE_DEMO: &str = "home.hideDemoProject";

/// The egui id a corner box stands under, by its automation key.
fn corner_id(key: &str) -> egui::Id {
    egui::Id::unique(("filmcraft.home.corner", key))
}

/// Whether the corner boxes `keys` of the card or row `item` show: while the pointer is over it, or it or one of the
/// boxes has keyboard focus, so Tab reaches them from the card and goes between them. `list` is the grid or table
/// `item` is in (its id, and which place of its order `item` has): the keyboard's focus is on the list, whose lead is
/// the card the keys are at.
fn corner_shows(ui: &egui::Ui, item: (egui::Rect, egui::Id), list: (egui::Id, usize), keys: &[&str]) -> bool {
    let ctx = ui.ctx();
    if ui.rect_contains_pointer(item.0) || focus::has(ctx, item.1) {
        return true;
    }
    if focus::has(ctx, list.0) && lead_position(ctx, list.0) == Some(list.1) {
        return true;
    }
    keys.iter().any(|key| corner_focused(ctx, key))
}

/// Where a corner box stands.
#[derive(Clone, Copy)]
pub(super) enum Corner {
    /// In the top end corner of a picture, with this many boxes after it.
    Picture(egui::Rect, u8),
    /// At the end of a table's row.
    Row(egui::Rect),
}

impl Corner {
    /// The box's square, set in from the edges.
    fn rect(self, tokens: &UiTokens) -> egui::Rect {
        let (side, tight) = (tokens.size.control.md, tokens.space.gap.tight);
        let (corner, gap, after) = match self {
            Self::Picture(picture, after) => (picture.right_top(), tight, f32::from(after)),
            Self::Row(row) => (row.right_top(), (row.height() - side) / 2.0, 0.0),
        };
        egui::Rect::from_min_size(corner + egui::vec2(-gap - side - after * (side + tight), gap), egui::Vec2::splat(side))
    }
}

/// The box that closes the open project `name`, drawn while [`corner_shows`]. Returns whether it was pressed.
pub(super) fn close_box(ui: &mut egui::Ui, corner: Corner, name: &str, key: &str) -> bool {
    corner_box(ui, corner, "close", (tlf!("Close {name}", name), tl!("Close")), key)
}

/// The minus sign at the end of a recent project's `row`, which takes the project `name` off the list: not a trash
/// can, as the project's file stays. Returns whether it was pressed.
pub(super) fn remove_box(ui: &mut egui::Ui, row: egui::Rect, name: &str, key: &str) -> bool {
    let label = tlf!("Remove {name} from Recent Files", name);
    corner_box(ui, Corner::Row(row), "minus", (label, tl!("Remove from Recent Files")), key)
}

/// Whether the corner box `key` has keyboard focus.
pub(super) fn corner_focused(ctx: &egui::Context, key: &str) -> bool {
    ctx.data(|d| d.get_temp(corner_id(key))).is_some_and(|id| focus::has(ctx, id))
}

/// The trash can that hides the Demo project card, in the corner of its thumbnail `picture`, before the Close box
/// while the demo is open (`beside_close`). Returns whether it was pressed.
fn hide_demo_box(ui: &mut egui::Ui, picture: egui::Rect, beside_close: bool) -> bool {
    let label = tl!("Hide Demo Project");
    corner_box(ui, Corner::Picture(picture, u8::from(beside_close)), "trash", (label.to_string(), label), HIDE_DEMO)
}

/// A small button over the corner of a thumbnail or the end of a row. At rest it is a quiet grey icon: on a row with
/// no face of its own, on a picture over a see-through one in the panel's colour, so it reads on any picture. Under
/// the pointer (or with focus) its face lifts to a lighter grey (a darker one in a light theme) and its icon takes the
/// text's ink. Not red: it deletes nothing. Returns whether it was pressed.
fn corner_box(ui: &mut egui::Ui, corner: Corner, icon: &'static str, (label, tooltip): (String, &str), key: &str) -> bool {
    let id = corner_id(key);
    let ctx = ui.ctx().clone();
    let env = Env::of(ui);
    let at = corner.rect(&env.tokens);
    // The button gives the box its role, name, focus, key and automation id, drawn fully transparent: the face is
    // painted below, over the picture or the row's text.
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(at).id_salt(id));
    child.set_opacity(0.0);
    let button = IconButton::new(IconId::new(icon))
        .label(label)
        .tooltip(tooltip.to_string())
        .variant(Variant::GHOST)
        .size(ControlSize::Md)
        .automation_key(key)
        .show(&mut child);
    // Read before taking the context's data lock: `has_focus` reads the context too.
    let (focused, button_id) = (button.response.has_focus(), button.response.id);
    ctx.data_mut(|d| d.insert_temp(id, button_id));
    let sx = craft::ui::style::StyleCx::of_env(&ctx, &env);
    let tokens = sx.tokens;
    let color = |rgba| sx.color(rgba).egui();
    let (panel, text) = (color(tokens.color.surface.panel), color(tokens.color.text.normal));
    let rounding = UiTokens::corner(tokens.shape.radius.control);
    let painter = ui.painter();
    let ink = if button.response.hovered() || focused {
        painter.rect_filled(at, rounding, panel.lerp_to_gamma(text, 0.2));
        text
    } else {
        match corner {
            Corner::Picture(..) => {
                painter.rect_filled(at, rounding, panel.gamma_multiply(0.75));
            }
            // The row's own colour under the pointer, over the text the icon would stand on.
            Corner::Row(_) => {
                painter.rect_filled(at, rounding, panel);
                painter.rect_filled(at, rounding, color(tokens.color.state.hover));
            }
        }
        color(tokens.color.text.muted)
    };
    let glyph = IconSpec::svg(IconId::new(icon)).data_color(DataColor::new(ink));
    paint_icon(painter, &env.tokens, env.direction, egui::Rect::from_center_size(at.center(), egui::Vec2::splat(tokens.size.icon.sm)), &glyph);
    if focused {
        let ring = egui::Stroke::new(tokens.stroke.focus, color(tokens.color.line.focus));
        painter.rect_stroke(at, rounding, ring, egui::StrokeKind::Inside);
    }
    // A press can put another box or row under the pointer, so the rest of a double-click is not a press of that one.
    let again = ctx.input(|i| {
        let primary = egui::PointerButton::Primary;
        i.pointer.button_double_clicked(primary) || i.pointer.button_triple_clicked(primary)
    });
    craft::ui::contract::clicked(&button) && !again
}

/// Shows the Home page: the starting points, the recent projects and the community links.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    follow_open(app, &ctx);
    // The open project's card: the demo's, or its file's row in Recent Projects (the list holds the paths as
    // `Session::path` gives them).
    let open = app.project_open();
    let demo_open = open && app.session.demo_open();
    let open_path = if open { app.session.path.clone() } else { None };
    let (mut close_action, mut hide_action) = (false, false);
    let rows = recent::rows(&ctx, &app.session.prefs.general.recent_projects, &app.session.services);
    // New Project and Open Project… stand in the sidebar; the page offers the demo as a card. Importing files, Bars
    // and Tone and the demo footage are for a project already open: they are on the Import tab, in File ▸ Import and
    // File ▸ New, and dropping files on the window.
    let mut cards = Vec::new();
    if !app.session.prefs.general.hide_demo_project {
        cards.push((DEMO, tl!("Demo project"), "sequence"));
    }
    let thumbnails = Thumbnails::<demo_poster::DemoPoster>::in_context(&ctx, "filmcraft.home.demoPoster", ThumbnailOptions::new());
    let poster = demo_poster::PosterSource;
    let mark = super::about::wordmark();
    let svg = if app.ui.dark { mark.dark.unwrap_or(mark.svg) } else { mark.svg };
    let mut card_action = None;
    let mut recent_action = None;
    let mut link_action = None;
    // The sidebar stands on the page's own surround, which the start page paints only behind itself.
    let env = Env::of(ui);
    let look = SurroundLook::of(&env.tokens).shown(env.canvas_pattern);
    let whole = ui.available_rect_before_wrap();
    paint_surround(ui.painter(), CheckerArea::Rect(whole, egui::CornerRadius::ZERO), &look);
    let mut sidebar_rect = None;
    let mut buttons_bottom = 0.0;
    Grid::new(&COLUMNS).fill().show(ui, |ui, _| {
        let side = ui.available_rect_before_wrap();
        let (start, open_id, bottom) = sidebar(ui);
        buttons_bottom = bottom;
        card_action = card_action.or(start);
        // A rule down the sidebar's end edge sets it apart from the page.
        let sx = craft::ui::style::StyleCx::of_env(ui.ctx(), &env);
        let line = egui::Stroke::new(sx.tokens.stroke.thin, sx.color(sx.tokens.color.line.divider).egui());
        let x = side.left() + env.tokens.size.control.md * SIDEBAR_CONTROLS;
        ui.painter().vline(x, whole.y_range(), line);
        sidebar_rect = Some(egui::Rect::from_x_y_ranges(side.left()..=x, whole.y_range()));
        Stack::new().fill().gap(Gap::None).show(ui, |ui, _| {
            // Each section applies only the events in its own pass; a measuring pass does not replay input.
            let _ = StartScreen::new(Bind::given(RecentView::List), Bind::given(RecentSort::Opened), &[])
                .layout(StartLayout::Greeting)
                .recent_rows(RecentRows::Inline)
                .offers_new(false)
                .offers_open(false)
                // The recent projects are the page's own table, with their details in columns.
                .max_recent(0)
                // One column: the starting points and the recent projects, a page section's gap apart.
                .section(StartPlace::BeforeRecent, |ui, _| {
                    Stack::new().gap(Gap::PageSection).fill_width().show(ui, |ui, _| {
                        Stack::new().gap(Gap::CardRow).fill_width().show(ui, |ui, _| {
                            // The page's title greets, larger than a section heading, and the cards a card row's gap under it.
                            Text::new(tl!("Welcome to FilmCraft")).role(TypeRole::PageTitle).show(ui);
                            let source = keyed(&cards, |card| card.0);
                            // The start page scrolls; the grid takes its full height inside it.
                            // Production's source cards: flat, the glyph large in the accent at the top start, a glyph and a half of
                            // picture and under five glyphs wide inside the card's roomy padding (q842's start page, rows 1652 and 1777).
                            let grid = TileGrid::new(tl!("Start a project"))
                                .card()
                                .card_text(CardText::Source)
                                .thumb_size(ThumbSize::Large)
                                .zoom(GridZoom::Fixed(f64::from(SOURCE_CARD_GLYPHS)))
                                .aspect(SOURCE_CARD_ASPECT)
                                .activate(ActivateOn::Click)
                                .natural_height(true);
                            let result = grid.show_items(ui, &source, &mut |key, _| {
                                let card = cards.iter().find(|card| card.0 == *key);
                                let Some((cmd, title, icon)) = card else { return Tile::new("") };
                                let mut tile = Tile::new(*title).automation_key(format!("home.{cmd}"));
                                if *cmd == DEMO && demo_open {
                                    // A quiet line under the name says it is the open project, in words, with no badge over
                                    // the poster; it is part of the card's name for a screen reader.
                                    tile = tile.detail(tl!("Open now"));
                                }
                                if *cmd == DEMO {
                                    // The demo's opening frame, rendered off the UI thread; the placeholder shows until it lands.
                                    let picture = Picture::rendered(*title, demo_poster::DemoPoster, &thumbnails, &poster);
                                    tile.picture(ThumbAspect::new(16, 9), picture)
                                } else {
                                    // The glyph in the accent, centred in its 16:9 frame as the poster fills its own.
                                    let glyph = IconSpec::svg(IconId::new(icon)).ink(Ink::Accent);
                                    tile.thumb(ThumbAspect::new(16, 9), move |cx, rect| {
                                        let side = rect.height() * SOURCE_GLYPH_SHARE;
                                        cx.icon(egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(side)), &glyph);
                                    })
                                }
                            });
                            // The demo card's boxes, in its thumbnail's top end corner, which stands the card's roomy padding
                            // in from the card's: the trash can, and the Close box while the demo is open.
                            let list = result.response.response.id;
                            if let Some(row) = result.response.shown.iter().find(|row| row.key == DEMO) {
                                let at = cards.iter().position(|card| card.0 == DEMO).unwrap_or_default();
                                let tokens = &Env::of(ui).tokens;
                                let pad = tokens.space.pad.roomy;
                                let thumb = egui::Rect::from_min_max(row.rect.min + egui::vec2(pad, pad), row.rect.max - egui::vec2(pad, pad));
                                if corner_shows(ui, (row.rect, row.id), (list, at), &[HIDE_DEMO, CLOSE_DEMO]) {
                                    if hide_demo_box(ui, thumb, demo_open) {
                                        hide_action = true;
                                        // The trash can goes with the card, the page's last: the keyboard's place moves to
                                        // Open Project…, before it in Tab order.
                                        focus::request(&ctx, FocusTarget::Id(open_id.unwrap_or(list)));
                                    }
                                    if demo_open && close_box(ui, Corner::Picture(thumb, 0), tl!("Demo project"), CLOSE_DEMO) {
                                        close_action = true;
                                    }
                                }
                            }
                            // Only the open project's card has a menu: Close.
                            if result.response.menu.as_ref().is_some_and(|request| request.key == DEMO && demo_open) {
                                let choices = [MenuEntry::new("close", tl!("Close")).full_key("home.cardMenu.close")];
                                if Menu::context(tl!("Start a project"), &result.response.response).pick(ui, &choices).picked == Some("close") {
                                    close_action = true;
                                }
                            }
                            for event in result.response.events {
                                // A press on a corner box is not the card's.
                                if let CollectionEvent::Activate(key) = event
                                    && !close_action
                                    && !hide_action
                                {
                                    card_action = Some(key);
                                }
                            }
                        });
                        if let Some(action) = recent::show(ui, &rows, open_path.as_deref()) {
                            recent_action = Some(action);
                        }
                    });
                })
                .show(ui);
        });
    });
    if let Some(side) = sidebar_rect {
        link_action = community(ui, side, buttons_bottom, svg);
    }
    if close_action {
        close(app, &ctx);
    }
    if hide_action {
        match crate::menus::invoke(app, &ctx, HIDE_DEMO, json!({})) {
            // Without a preferences file the choice lasts for this session only.
            Ok(reply) if reply.get("saved").and_then(serde_json::Value::as_bool) == Some(false) => {
                announce(&ctx, tl!("Demo project hidden for this session only"), Politeness::Polite)
            }
            Ok(_) => announce(&ctx, tl!("Demo project hidden"), Politeness::Polite),
            Err(e) => app.status(e),
        }
    }
    if card_action == Some(OPEN) {
        open_project(app, &ctx);
    } else if let Some(cmd) = card_action {
        // The open demo's card goes back into it, as it stands; the other cards start their project.
        let started = if cmd == DEMO && demo_open { Ok(serde_json::Value::Null) } else { crate::menus::invoke(app, &ctx, cmd, json!({})) };
        match started {
            // A prompt answers first; the page stays until a project opens.
            Ok(reply) if reply.get("dialog").is_some() => {}
            Ok(_) => app.ui.mode = crate::state::Mode::Edit,
            Err(e) => app.status(e),
        }
    }
    if let Some(url) = link_action {
        crate::links::open(app, &ctx, url);
    }
    match recent_action {
        // The open project's row goes back into it, as it stands, not as its file last saved it.
        Some(RecentAction::Open(path)) if open_path.as_deref() == Some(path.as_str()) => app.ui.mode = crate::state::Mode::Edit,
        Some(RecentAction::Close) => close(app, &ctx),
        Some(RecentAction::Open(path)) => {
            if super::save_prompts::ask_before_open(app, &ctx, &path, true, Vec::new()).is_none() {
                match crate::menus::invoke(app, &ctx, "file.open", json!({"path": path})) {
                    Ok(_) => app.ui.mode = crate::state::Mode::Edit,
                    Err(e) => app.status(e),
                }
            }
        }
        Some(RecentAction::Remove(path)) => {
            let name = rows.iter().find(|row| row.path == path).map_or(path.as_str(), |row| row.name.as_str());
            match crate::menus::invoke(app, &ctx, "file.removeRecent", json!({"path": path})) {
                Ok(_) => announce(&ctx, tlf!("{name} removed from Recent Files", name), Politeness::Polite),
                Err(e) => app.status(e),
            }
        }
        Some(RecentAction::Clear) => {
            if let Err(e) = crate::menus::invoke(app, &ctx, "file.clearRecent", json!({})) {
                app.status(e);
            }
        }
        Some(RecentAction::Reveal(path)) => request_open(&ctx, OpenRequest::Reveal(path.into())),
        None => {}
    }
}
