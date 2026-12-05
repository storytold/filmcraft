//! Drawing for the tour: the dimmed screen with a cut-out around the target, and the step card.
//! The dimming is paint only (it takes no input), so everything under it stays usable.

use egui::{Align2, Id, Order, Pos2, Rect, RichText, Stroke, Vec2, pos2, vec2};

use super::lesson::Step;
use super::tour::{CardAction, Target};
use crate::FilmcraftApp;

/// Space kept around the spotlighted rect.
const PAD: f32 = 6.0;
/// Gap between the target and the card.
const GAP: f32 = 12.0;
const CARD_WIDTH: f32 = 320.0;

pub(crate) struct Card<'a> {
    pub step: &'a Step,
    pub index: usize,
    pub total: usize,
    pub target: Option<Target>,
    pub missing: bool,
    pub manual: bool,
    pub show_hint: bool,
    /// The step just changed: move egui's focus for it.
    pub take_focus: bool,
    /// The step is answered on the card (Next, or Skip for a missing control), so the card takes
    /// the focus. Otherwise the card gives focus up: a focused button would swallow the
    /// single-key shortcut the step teaches.
    pub focus_card: bool,
}

/// Paint the spotlight and the card; returns the card button pressed.
pub(crate) fn draw(ctx: &egui::Context, app: &mut FilmcraftApp, card: &Card) -> Option<CardAction> {
    let screen = ctx.content_rect();
    let tokens = app.tokens;
    // A target in a floating OS window is in that window's coordinates: the main window is left
    // undimmed and the card centred rather than pointing at a wrong place.
    let spot = card.target.filter(|t| t.window.is_none()).map(|t| t.rect.expand(PAD));
    let painter = ctx.layer_painter(egui::LayerId::new(Order::Foreground, Id::unique("learn.overlay")));
    let dim = tokens.app_bg.gamma_multiply(0.55);
    match spot {
        Some(hole) => {
            for r in around(screen, hole) {
                painter.rect_filled(r, 0.0, dim);
            }
            painter.rect_stroke(hole, 4.0, Stroke::new(2.0, tokens.focus), egui::StrokeKind::Outside);
        }
        None if card.target.is_none() => {
            painter.rect_filled(screen, 0.0, dim);
        }
        None => {}
    }

    let area_id = Id::unique("learn.card");
    let size = ctx.memory(|m| m.area_rect(area_id)).map_or(vec2(CARD_WIDTH, 140.0), |r| r.size());
    let pos = match spot {
        Some(hole) => place(screen, hole, size),
        None => screen.center() - size / 2.0,
    };
    let mut pressed = None;
    let drawn = egui::Area::new(area_id).order(Order::Foreground).fixed_pos(pos).constrain(true).show(ctx, |ui| {
        egui::Frame::popup(ui.style()).fill(tokens.panel_bg).stroke(Stroke::new(1.0, tokens.field_border)).show(ui, |ui| {
            ui.set_width(CARD_WIDTH - 16.0);
            let counter = tlf!("{n} / {total}", n = card.index + 1, total = card.total);
            ui.label(RichText::new(counter).color(tokens.text_dim).small());
            let text = if card.missing { format!("{}\n{}", tl!("Can't find this control."), card.step.text) } else { card.step.text.clone() };
            let body = ui.label(RichText::new(text).color(tokens.text));
            // a live region: a new step's text is read out without moving focus to it
            if ui.ctx().has_accesskit_node(body.id) {
                ui.ctx().accesskit_node_builder(body.id, |node| node.set_live(egui::accesskit::Live::Polite));
            }
            if let Some(key) = &card.step.shortcut {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(tl!("Shortcut:")).color(tokens.text_dim));
                    egui::Frame::new().stroke(Stroke::new(1.0, tokens.control_border)).corner_radius(3.0).inner_margin(vec2(5.0, 1.0)).show(ui, |ui| {
                        ui.label(RichText::new(key).monospace().color(tokens.text));
                    });
                });
            }
            if card.show_hint
                && let Some(hint) = &card.step.hint
            {
                ui.label(RichText::new(hint).italics().color(tokens.text_dim));
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let back = ui.add_enabled(card.index > 0, egui::Button::new(tl!("Back")));
                app.auto.add_response("learn.card.back", &back, tl!("Back"));
                let next = card.manual.then(|| {
                    let next = ui.button(tl!("Next"));
                    app.auto.add_response("learn.card.next", &next, tl!("Next"));
                    next
                });
                let skip = ui.button(tl!("Skip"));
                app.auto.add_response("learn.card.skip", &skip, tl!("Skip"));
                let exit = ui.button(tl!("Exit tour"));
                app.auto.add_response("learn.card.exit", &exit, tl!("Exit tour"));
                if card.take_focus {
                    if card.focus_card {
                        // the card's main control: Enter or Space continue, and Tab still leaves it
                        let main = if card.missing { &skip } else { next.as_ref().unwrap_or(&skip) };
                        main.request_focus();
                    } else {
                        for b in [Some(&back), next.as_ref(), Some(&skip), Some(&exit)].into_iter().flatten().filter(|b| b.has_focus()) {
                            b.surrender_focus();
                        }
                    }
                }
                pressed = if back.clicked() {
                    Some(CardAction::Back)
                } else if next.as_ref().is_some_and(egui::Response::clicked) {
                    Some(CardAction::Next)
                } else if skip.clicked() {
                    Some(CardAction::Skip)
                } else if exit.clicked() {
                    Some(CardAction::Exit)
                } else {
                    None
                };
            });
        });
    });
    app.auto.add("learn.card", drawn.response.rect, tl!("Tour step"));
    pressed
}

/// The parts of `screen` outside `hole`: above, below, left and right of it.
fn around(screen: Rect, hole: Rect) -> [Rect; 4] {
    let hole = hole.intersect(screen);
    [
        Rect::from_min_max(screen.min, pos2(screen.max.x, hole.min.y)),
        Rect::from_min_max(pos2(screen.min.x, hole.max.y), screen.max),
        Rect::from_min_max(pos2(screen.min.x, hole.min.y), pos2(hole.min.x, hole.max.y)),
        Rect::from_min_max(pos2(hole.max.x, hole.min.y), pos2(screen.max.x, hole.max.y)),
    ]
}

/// The card's top-left: right of the target, else left, below, above; clamped to the screen.
pub(crate) fn place(screen: Rect, hole: Rect, size: Vec2) -> Pos2 {
    let centred_y = hole.center().y - size.y / 2.0;
    let centred_x = hole.center().x - size.x / 2.0;
    let candidates = [
        pos2(hole.max.x + GAP, centred_y),
        pos2(hole.min.x - GAP - size.x, centred_y),
        pos2(centred_x, hole.max.y + GAP),
        pos2(centred_x, hole.min.y - GAP - size.y),
    ];
    let clamp = |p: Pos2| {
        let max = (screen.max - size).max(screen.min.to_vec2().to_pos2());
        pos2(p.x.clamp(screen.min.x, max.x), p.y.clamp(screen.min.y, max.y))
    };
    candidates
        .into_iter()
        .map(clamp)
        .find(|&p| !Rect::from_min_size(p, size).intersects(hole))
        .unwrap_or_else(|| clamp(Align2::CENTER_CENTER.align_size_within_rect(size, screen).min))
}
