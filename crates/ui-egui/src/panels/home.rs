//! Home page, behind the header's house: starting a project, opening the demo or a recent project, and the community
//! links. With no project open it is the launch screen; the Import tab (`panels::import_mode`) adds media to the open
//! project.

mod demo_poster;
mod recent;

use craft::behavior::{IconId, keyed};
use craft::theme::{ControlSize, Variant};
use craft::ui::buttons::Button;
use craft::ui::contract::{ActivateOn, Bind, CollectionEvent, Gap, Pad, PadEdges, Props as _, RowAlign, Show as _, ShowCollection as _, ShowContainer as _};
use craft::ui::display::{Picture, Shade, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::{ThumbAspect, ThumbSize};
use craft::ui::primitives::textures::{ThumbnailOptions, Thumbnails};
use craft::ui::primitives::{CheckerArea, IconSpec, paint_surround};
use craft::ui::runtime::env::Env;
use craft::ui::runtime::open::{OpenRequest, request_open};
use craft::ui::shell::{RecentRows, RecentSort, RecentView, StartLayout, StartPlace, StartScreen};
use craft::ui::style::{Ink, SurroundLook, TypeRole};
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

/// Shows the Home page: the starting points, the recent projects and the community links.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    let rows = recent::rows(&ctx, &app.session.prefs.general.recent_projects, &*app.session.services);
    // The starting points, in order. Importing files, Bars and Tone and the demo footage are for a project already
    // open: they are on the Import tab, in File ▸ Import and File ▸ New, and dropping files on the window.
    let cards = [("file.newProject", tl!("New Project"), "new_file"), ("file.openDemoProject", tl!("Demo project"), "sequence")];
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
                                let tile = Tile::new(*title).automation_key(format!("home.{cmd}"));
                                if *cmd == "file.openDemoProject" {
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
                            for event in result.response.events {
                                if let CollectionEvent::Activate(key) = event {
                                    card_action = Some(key);
                                }
                            }
                        });
                        if let Some(action) = recent::show(ui, &rows) {
                            recent_action = Some(action);
                        }
                    });
                })
                .show(ui);
        });
    if let Some(cmd) = card_action {
        if let Err(e) = crate::menus::invoke(app, &ctx, cmd, json!({})) {
            app.status(e);
        }
        app.ui.mode = crate::state::Mode::Edit;
    }
    if let Some(url) = link_action {
        crate::links::open(app, &ctx, url);
    }
    match recent_action {
        Some(RecentAction::Open(path)) => {
            if super::save_prompts::ask_before_open(app, &ctx, &path, true).is_none() {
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
