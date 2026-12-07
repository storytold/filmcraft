//! Import page: media sources, recent projects and community links.

use craft::behavior::{IconId, keyed};
use craft::theme::Variant;
use craft::ui::buttons::Button;
use craft::ui::contract::{ActivateOn, Bind, CollectionEvent, Gap, Props as _, Show as _, ShowCollection as _, ShowContainer as _};
use craft::ui::display::{Picture, Shade, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::ThumbSize;
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::open::{OpenRequest, request_open};
use craft::ui::shell::{RecentFile, RecentRows, RecentSort, RecentView, StartAction, StartLayout, StartPlace, StartScreen};
use craft::ui::style::TypeRole;
use craft::ui::tile_grid::{CardText, GridZoom, Tile, TileGrid};
use serde_json::json;

use crate::FilmcraftApp;

/// A source card's picture is this many glyphs (the large thumbnail step) wide: production's cards were about 260
/// points wide, the picture the card's roomy padding in from each side.
const SOURCE_CARD_GLYPHS: f32 = 4.75;

/// A source card's picture is this many glyphs high, its glyph at the top and the rest left open: production's cards
/// stood the glyph at their top and the name well under it, about 150 points tall in all.
const SOURCE_CARD_ROWS: f32 = 1.5;

/// Shows import sources and recent projects.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    let recent: Vec<_> = app
        .session
        .prefs
        .general
        .recent_projects
        .iter()
        .take(6)
        .map(|path| RecentFile::new(path.as_str(), crate::menus::recent_name(path)).icon(IconId::new("sequence")))
        .collect();
    let cards = [
        ("file.import", tl!("Browse files…"), tl!("Movies, audio and stills from disk"), "folder"),
        ("file.importDemoFootage", tl!("Demo footage"), tl!("Six procedural 1080p clips with sound"), "film"),
        ("file.openDemoProject", tl!("Demo project"), tl!("A cut sequence with transitions, effects and music"), "sequence"),
        ("file.newBarsAndTone", tl!("Bars and Tone"), tl!("SMPTE HD bars with 1 kHz reference tone"), "grid"),
    ];
    let mark = super::about::wordmark();
    let svg = if app.ui.dark { mark.dark.unwrap_or(mark.svg) } else { mark.svg };
    let mut card_action = None;
    let mut link_action = None;
    // Each section applies only the events in its own pass; a measuring pass does not replay input.
    let out = StartScreen::new(Bind::given(RecentView::List), Bind::given(RecentSort::Opened), &recent)
        .layout(StartLayout::Greeting)
        // Production's recent projects: one line each, the folder dim after the name, under a heading with no rule.
        .recent_rows(RecentRows::Inline)
        .offers_new(false)
        .offers_open(false)
        .max_recent(if recent.is_empty() { 0 } else { 6 })
        .section(StartPlace::BeforeRecent, |ui, _| {
            Stack::new().gap(Gap::CardRow).fill_width().show(ui, |ui, _| {
                // Production's page title, larger than a section heading (q842), and the cards a card row's gap under its
                // subtitle.
                Stack::new().gap(Gap::PageTitle).show(ui, |ui, _| {
                    Text::new(tl!("Import")).role(TypeRole::PageTitle).show(ui);
                    Text::new(tl!("Add media to your project. Drop files or folders anywhere in the window, or choose a source below."))
                        .shade(Shade::Muted)
                        .show(ui);
                });
                let source = keyed(&cards, |card| card.0);
                // The start page scrolls; the grid takes its full height inside it.
                // Production's source cards: flat, the glyph large in the accent at the top start, a glyph and a half of
                // picture and under five glyphs wide inside the card's roomy padding (q842's start page, rows 1652 and 1777).
                let grid = TileGrid::new(tl!("Import"))
                    .card()
                    .card_text(CardText::Source)
                    .thumb_size(ThumbSize::Large)
                    .zoom(GridZoom::Fixed(f64::from(SOURCE_CARD_GLYPHS)))
                    .aspect(SOURCE_CARD_GLYPHS / SOURCE_CARD_ROWS)
                    .detail_line()
                    .activate(ActivateOn::Click)
                    .natural_height(true);
                let result = grid.show_items(ui, &source, &mut |key, _| {
                    let card = cards.iter().find(|card| card.0 == *key);
                    if let Some((cmd, title, detail, icon)) = card {
                        Tile::new(*title).icon(IconSpec::svg(IconId::new(icon))).detail(*detail).automation_key(format!("import.{cmd}"))
                    } else {
                        Tile::new("")
                    }
                });
                for event in result.response.events {
                    if let CollectionEvent::Activate(key) = event {
                        card_action = Some(key);
                    }
                }
            });
        })
        .section(StartPlace::AfterSections, |ui, _| {
            Row::new().show(ui, |ui, _| {
                Picture::svg("ArtCraft", svg).show(ui);
                Text::new(tl!("Community")).role(TypeRole::Heading).show(ui);
            });
            Row::new().wrap(true).show(ui, |ui, _| {
                for (i, (id, label, url)) in crate::links::ALL.iter().take(4).enumerate() {
                    let text = if i == 0 { tl!("Join us on Discord") } else { crate::i18n::t(label) };
                    let icon = ["chat", "globe", "globe", "code"][i];
                    // Production: the Discord call to action filled with the accent, the other links plain text with glyphs.
                    let variant = if i == 0 { Variant::PRIMARY } else { Variant::GHOST };
                    let button = Button::new(text)
                        .icon(IconSpec::svg(IconId::new(icon)))
                        .variant(variant)
                        .tooltip(*url)
                        .automation_key(format!("import.link.{}", id.trim_start_matches("help.")));
                    if button.show(ui).clicked() {
                        link_action = Some(*url);
                    }
                }
            });
        })
        .show(ui);
    if let Some(cmd) = card_action {
        let _ = crate::menus::invoke(app, &ctx, cmd, json!({}));
        app.ui.mode = crate::state::Mode::Edit;
    }
    if let Some(url) = link_action {
        crate::links::open(app, &ctx, url);
    }
    for action in out.actions {
        match action {
            StartAction::OpenRecent(path) => {
                let path = path.to_string_lossy().into_owned();
                if super::save_prompts::ask_before_open(app, &ctx, &path, true).is_none()
                    && crate::menus::invoke(app, &ctx, "file.open", json!({"path": path})).is_ok()
                {
                    app.ui.mode = crate::state::Mode::Edit;
                }
            }
            StartAction::RemoveRecent(path) => {
                if let Err(e) = crate::menus::invoke(app, &ctx, "file.removeRecent", json!({"path": path.to_string_lossy()})) {
                    app.status(e);
                }
            }
            StartAction::ClearRecent => {
                if let Err(e) = crate::menus::invoke(app, &ctx, "file.clearRecent", json!({})) {
                    app.status(e);
                }
            }
            StartAction::RevealRecent(path) => request_open(&ctx, OpenRequest::Reveal(path)),
            _ => {}
        }
    }
}
