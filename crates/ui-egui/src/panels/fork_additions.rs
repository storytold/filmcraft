//! The Fork Additions panel: a visual overview of everything this fork added, grouped by area,
//! with a `[Fork]` badge on the features that also carry one in menus and panels.
//!
//! Automation ids: the panel tab `panel.tab.ForkAdditions`, `fork.additions.count`, and one
//! `fork.additions.<feature id>` per feature.

use craft::theme::variant::{Emphasis, Tone};
use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Badge, BadgeShape, Shade, Text};
use craft::ui::layout_components::Row;
use craft::ui::sections::Panel;
use craft::ui::style::TypeRole;
use egui::Rect;

use crate::FilmcraftApp;
use crate::fork::{FEATURES, ForkCategory, ForkFeature};

fn fork_badge() -> Badge {
    Badge::new(tl!("Fork").to_string())
        .shape(BadgeShape::Tag)
        .variant(craft::ui::style::Variant::look(Emphasis::Soft, Tone::Accent))
        .tooltip(tl!("Added in this fork").to_string())
}

pub(crate) fn panel(_app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("fork-additions-panel"));
    child.set_clip_rect(rect);
    Panel::new(tl!("Fork Additions").to_string()).show(&mut child, |ui, _| {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            super::graphics::section_rows(ui, |ui| {
                Text::new(tlf!("{n} fork additions", n = FEATURES.len()))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .automation_key("fork.additions.count")
                    .show(ui);
                for category in ForkCategory::ALL {
                    let features: Vec<&ForkFeature> = FEATURES.iter().filter(|feature| feature.category == category).collect();
                    if features.is_empty() {
                        continue;
                    }
                    Row::new().show(ui, |ui, _| {
                        Text::new(category.label()).role(TypeRole::Heading).show(ui);
                        Badge::count(features.len() as u32).show(ui);
                    });
                    for feature in features {
                        Row::new().wrap(true).show(ui, |ui, _| {
                            fork_badge().show(ui);
                            Text::new(crate::i18n::t(feature.title).to_string())
                                .role(TypeRole::BodyStrong)
                                .automation_key(format!("fork.additions.{}", feature.id))
                                .show(ui);
                        });
                        Text::new(crate::i18n::t(feature.description).to_string()).role(TypeRole::Body).shade(Shade::Muted).show(ui);
                    }
                }
            });
        });
    });
}
