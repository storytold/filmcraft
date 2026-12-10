//! Home page, behind the header's house: starting a project, opening one from a file (Open Project…, as File ▸ Open
//! Project… does), the demo or a recent project, and the community links. With no project open it is the launch screen; the Import tab (`panels::import_mode`) adds media to the open
//! project. With one open, its card (the Demo project card, or its row in Recent Projects) says so: a click goes back
//! into it, and the red Close box in its top end corner (shown on hover or focus) or its context menu's Close closes
//! it as File ▸ Close Project does.

mod demo_poster;
mod recent;

use craft::behavior::{IconId, keyed};
use craft::theme::variant::{Emphasis, Tone};
use craft::theme::{ControlSize, Variant};
use craft::ui::buttons::{Button, IconButton};
use craft::ui::contract::{
    ActivateOn, Bind, CollectionEvent, Entry as MenuEntry, Gap, Pad, PadEdges, Props as _, RowAlign, Show as _, ShowCollection as _, ShowContainer as _,
};
use craft::ui::display::{Picture, Shade, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::{ThumbAspect, ThumbSize};
use craft::ui::menu::Menu;
use craft::ui::primitives::textures::{ThumbnailOptions, Thumbnails};
use craft::ui::primitives::{CheckerArea, IconSpec, paint_surround};
use craft::ui::runtime::env::Env;
use craft::ui::runtime::open::{OpenRequest, request_open};
use craft::ui::shell::{RecentRows, RecentSort, RecentView, StartLayout, StartPlace, StartScreen};
use craft::ui::style::{Ink, SurroundLook, TypeRole, UiTokens};
use craft::ui::tile_grid::{BadgeKind, BadgeSlot, CardText, GridZoom, Tile, TileBadge, TileGrid};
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

/// The community footer: the ArtCraft wordmark, the Discord call to action and the other links on one centred line.
/// Where the line does not fit at its links' gap it keeps one line at the tight gap rather than wrapping. Returns the
/// link clicked.
fn footer(ui: &mut egui::Ui, wordmark: &'static [u8], wide_id: egui::Id) -> Option<&'static str> {
    let mut clicked = None;
    // The line's width at the links' gap, from the last pass that drew it there.
    let wide = ui.ctx().data(|d| d.get_temp::<f32>(wide_id));
    let tight = wide.is_some_and(|w| ui.available_width() < w);
    let gap = if tight { Gap::Tight } else { Gap::PageLink };
    Stack::new().fill_width().pad(Pad::Roomy).pad_edges(PadEdges::Block).show(ui, |ui, _| {
        Row::new().fill_width().align(RowAlign::Center).show(ui, |ui, _| {
            let line = Row::new().gap(gap).show(ui, |ui, _| {
                Picture::svg("ArtCraft", wordmark).show(ui);
                Text::new(tl!("Community")).shade(Shade::Muted).show(ui);
                for (i, (id, label, url)) in crate::links::ALL.iter().take(4).enumerate() {
                    let text = if i == 0 { tl!("Join us on Discord") } else { crate::i18n::t(label) };
                    let icon = ["chat", "globe", "globe", "code"][i];
                    // The Discord call to action filled with the accent, the other links plain text with glyphs.
                    let variant = if i == 0 { Variant::PRIMARY } else { Variant::GHOST };
                    let button = Button::new(text)
                        .icon(IconSpec::svg(IconId::new(icon)))
                        .variant(variant)
                        .size(ControlSize::Sm)
                        .tooltip(*url)
                        .automation_key(format!("home.link.{}", id.trim_start_matches("help.")));
                    if button.show(ui).clicked() {
                        clicked = Some(*url);
                    }
                }
            });
            if !tight {
                let width = line.rect.width();
                ui.ctx().data_mut(|d| d.insert_temp(wide_id, width));
            }
        });
    });
    clicked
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

/// The red Close box in the top end corner of `anchor` (the open project's thumbnail, or its row), `side` across,
/// flush with its edges and rounded as its corner is (`corner`). It shows while the pointer is over `area` (the card or
/// row), or the card (`item`) or the box itself has keyboard focus, so Tab reaches it from the card. At rest it is a
/// see-through dark tab with a grey cross, quiet on any picture; under the pointer (or with focus) the bad tone's solid
/// red with a dark cross. Its start bottom corner is rounded, so it reads as a tab tucked into the corner. Returns
/// whether it was pressed.
pub(super) fn close_box(
    ui: &mut egui::Ui,
    (area, anchor): (egui::Rect, egui::Rect),
    item: egui::Id,
    (side, corner): (f32, f32),
    name: &str,
    key: &str,
) -> bool {
    let id = egui::Id::unique(("filmcraft.home.close", key));
    let ctx = ui.ctx().clone();
    let had_focus = ctx.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    if !(ui.rect_contains_pointer(area) || ctx.memory(|m| m.has_focus(item)) || had_focus) {
        return false;
    }
    let at = egui::Rect::from_min_size(egui::pos2(anchor.right() - side, anchor.top()), egui::Vec2::splat(side));
    // The button gives the box its role, name, focus, key and automation id, drawn fully transparent: the face is
    // painted below, and the see-through tab must not show the button's own glyph or hover fill.
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(at).id_salt(id));
    child.set_opacity(0.0);
    let button = IconButton::new(IconId::new("close"))
        .label(tlf!("Close {name}", name))
        .tooltip(tl!("Close").to_string())
        .variant(Variant::look(Emphasis::Ghost, Tone::Bad))
        .size(ControlSize::Sm)
        .automation_key(key)
        .show(&mut child);
    // Read before taking the context's data lock: `has_focus` reads the context too.
    let focused = button.response.has_focus();
    ctx.data_mut(|d| d.insert_temp(id, focused));
    let env = Env::of(ui);
    let sx = craft::ui::style::StyleCx::of_env(&ctx, &env);
    let tokens = sx.tokens;
    let color = |rgba| sx.color(rgba).egui();
    // The theme's two text inks, the darker and the lighter, so the tab reads the same in either appearance.
    let (normal, inverse) = (color(tokens.color.text.normal), color(tokens.color.text.on_inverse));
    let luma = |c: egui::Color32| u32::from(c.r()) * 3 + u32::from(c.g()) * 6 + u32::from(c.b());
    let (dark, light) = if luma(normal) < luma(inverse) { (normal, inverse) } else { (inverse, normal) };
    let hot = button.response.hovered() || focused;
    let (fill, ink) = if hot {
        (color(tokens.color.status.bad.solid), dark)
    } else {
        // A dark wash a little over half strength, and the light ink greyed a third of the way to the dark.
        (dark.gamma_multiply(0.55), light.lerp_to_gamma(dark, 0.3))
    };
    let rounding = egui::CornerRadius { ne: corner.round() as u8, sw: UiTokens::corner(tokens.shape.radius.control).sw, ..egui::CornerRadius::ZERO };
    let painter = ui.painter();
    painter.rect_filled(at, rounding, fill);
    let arm = at.shrink(side * 0.32);
    let stroke = egui::Stroke::new(tokens.stroke.thick, ink);
    painter.line_segment([arm.left_top(), arm.right_bottom()], stroke);
    painter.line_segment([arm.right_top(), arm.left_bottom()], stroke);
    if focused {
        painter.rect_stroke(at, rounding, egui::Stroke::new(tokens.stroke.focus, color(tokens.color.line.focus)), egui::StrokeKind::Inside);
    }
    craft::ui::contract::clicked(&button)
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
    let mut close_action = false;
    let rows = recent::rows(&ctx, &app.session.prefs.general.recent_projects, &app.session.services);
    // The starting points, in order. Importing files, Bars and Tone and the demo footage are for a project already
    // open: they are on the Import tab, in File ▸ Import and File ▸ New, and dropping files on the window.
    let cards = [("file.newProject", tl!("New Project"), "new_file"), (OPEN, tl!("Open Project…"), "folder"), (DEMO, tl!("Demo project"), "sequence")];
    let thumbnails = Thumbnails::<demo_poster::DemoPoster>::in_context(&ctx, "filmcraft.home.demoPoster", ThumbnailOptions::new());
    let poster = demo_poster::PosterSource;
    let mark = super::about::wordmark();
    let svg = if app.ui.dark { mark.dark.unwrap_or(mark.svg) } else { mark.svg };
    let mut card_action = None;
    let mut recent_action = None;
    let mut link_action = None;
    // The community links stand in a footer under the page, centred and quieter than the cards: the page scrolls above
    // them, they never cover it, and they come last in Tab order.
    let wide_id = egui::Id::unique("filmcraft.home.footerWidth");
    // The footer stands on the page's own surround, which the start page paints only behind itself.
    let env = Env::of(ui);
    let look = SurroundLook::of(&env.tokens).shown(env.canvas_pattern);
    paint_surround(ui.painter(), CheckerArea::Rect(ui.available_rect_before_wrap(), egui::CornerRadius::ZERO), &look);
    Stack::new()
        .fill()
        .gap(Gap::None)
        .footer(|ui, _| {
            if let Some(url) = footer(ui, svg, wide_id) {
                link_action = Some(url);
            }
        })
        .footer_gap(Gap::None)
        .show(ui, |ui, _| {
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
                            // Production's page title, larger than a section heading (q842), and the cards a card row's gap under it.
                            Text::new(tl!("Home")).role(TypeRole::PageTitle).show(ui);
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
                                    // In words, not only a look: the badge's tip is part of the card's name.
                                    let mut badge = TileBadge::new(
                                        BadgeSlot::StartTop,
                                        BadgeKind::Text(tl!("Open").into()),
                                        Tone::Accent,
                                        Some(tl!("This project is open").into()),
                                    );
                                    badge.part = Some("open".into());
                                    tile = tile.badge(badge);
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
                            // The open demo's card: the red Close box in its thumbnail's top end corner, which stands the
                            // card's roomy padding in from the card's.
                            if demo_open && let Some(row) = result.response.shown.iter().find(|row| row.key == DEMO) {
                                let tokens = &Env::of(ui).tokens;
                                let pad = tokens.space.pad.roomy;
                                let thumb = egui::Rect::from_min_max(row.rect.min + egui::vec2(pad, pad), row.rect.max - egui::vec2(pad, pad));
                                if close_box(ui, (row.rect, thumb), row.id, (tokens.size.control.md, 0.0), tl!("Demo project"), "home.close") {
                                    close_action = true;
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
                                // A press on the Close box is not the card's.
                                if let CollectionEvent::Activate(key) = event
                                    && !close_action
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
    if close_action {
        close(app, &ctx);
    }
    if card_action == Some(OPEN) {
        open_project(app, &ctx);
    } else if let Some(cmd) = card_action {
        // The open demo's card goes back into it, as it stands; the other cards start their project.
        let started = if cmd == DEMO && demo_open {
            Ok(serde_json::Value::Null)
        } else if let Some(asked) = super::save_prompts::ask_before_start(app, &ctx, cmd) {
            asked
        } else {
            crate::menus::invoke(app, &ctx, cmd, json!({}))
        };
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
            if let Err(e) = crate::menus::invoke(app, &ctx, "file.removeRecent", json!({"path": path})) {
                app.status(e);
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
