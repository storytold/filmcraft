//! Compact labels for the two fixed-width controls that share their text with a longer accessible name.
//! Keep the dock and shortcut models intact, including the full titles in menus, search and accessible names.
use std::collections::HashMap;

use egui::{Context, Rect, Shape, ViewportId, epaint::TextShape};

use super::{I18N, lang};
use crate::dock::PanelKind;

struct CommandLabels {
    cap: String,
    detail: Option<String>,
}

#[derive(Default)]
pub(crate) struct CompactLabels {
    viewport: ViewportId,
    keys: Vec<(Rect, &'static str)>,
    tabs: Vec<(ViewportId, Rect, PanelKind)>,
    commands: HashMap<String, CommandLabels>,
    details: Option<Rect>,
}

impl CompactLabels {
    pub(crate) fn tabs(&mut self, tabs: impl Iterator<Item = (ViewportId, Rect, PanelKind)>) {
        // A cached dock pass replays the previous drawing without reporting any new sources.
        let mut tabs = tabs.peekable();
        if tabs.peek().is_none() {
            return;
        }
        self.tabs.clear();
        self.tabs.extend(tabs.filter(|(_, _, p)| !matches!(p, PanelKind::Bin(_))));
    }

    pub(crate) fn shortcuts(&mut self, keymap: &craft::keymap::Keymap) {
        let language = lang();
        self.commands.clear();
        for def in keymap.catalog() {
            let name = I18N.tid(language, &def.command.id, &def.label);
            let short = I18N.get(language, "keycap", &def.label).map(|s| s.trim_end_matches('…').to_owned()).unwrap_or_else(|| initials(name));
            let detail = I18N.get(language, "keydetail", &def.label).map(str::to_owned);
            self.commands.insert(name.to_owned(), CommandLabels { cap: short, detail });
        }
    }

    pub(crate) fn close_shortcuts(&mut self) {
        self.commands.clear();
        self.keys.clear();
        self.details = None;
    }

    // Replayed paint chunks are shared with the dock cache. Copy only branches with a
    // replacement so the cached full-size layout is still available after resize.
    fn fit(&self, ctx: &Context, shape: &Shape) -> Option<Shape> {
        match shape {
            Shape::Vec(shapes) => {
                let mut edited = None;
                for (i, part) in shapes.iter().enumerate() {
                    if let Some(fitted) = self.fit(ctx, part) {
                        edited.get_or_insert_with(|| shapes.clone())[i] = fitted;
                    }
                }
                edited.map(Shape::Vec)
            }
            Shape::PaintChunk(shapes) => {
                let mut edited = None;
                for (i, part) in shapes.iter().enumerate() {
                    if let Some(fitted) = self.fit(ctx, &part.shape) {
                        edited.get_or_insert_with(|| shapes.to_vec())[i].shape = fitted;
                    }
                }
                edited.map(|v| Shape::PaintChunk(v.into()))
            }
            Shape::Text(text) => self.fit_text(ctx, text).map(Shape::Text),
            _ => None,
        }
    }

    // The links to the right of the keyboard are single-line controls. Preserve the scope
    // (e.g. Timeline vs. Source) even when a command has several panel-specific bindings.
    fn fit_detail(&self, ctx: &Context, text: &TextShape, width: f32) -> Option<TextShape> {
        let title = text.galley.job.text.as_str();
        let (name, scope) = title.strip_suffix(')').and_then(|s| s.rsplit_once(" (")).unwrap_or((title, ""));
        let command = self.commands.get(name)?;
        let language = lang();
        let scope =
            PanelKind::ALL.into_iter().find(|p| I18N.t(language, p.title()) == scope).and_then(|p| I18N.get(language, "tab", p.title())).unwrap_or(scope);
        let suffix = if scope.is_empty() { String::new() } else { format!(" ({scope})") };
        let detail = command.detail.as_deref().unwrap_or(name);
        layout(ctx, text, &format!("{detail}{suffix}"), width).or_else(|| layout(ctx, text, &format!("{}{suffix}", command.cap), width))
    }

    fn fit_text(&self, ctx: &Context, text: &TextShape) -> Option<TextShape> {
        let job = &text.galley.job;
        let title = job.text.as_str();
        if let Some(rect) = self.details
            && rect.contains(text.pos)
            && text.pos.x + text.galley.size().x > rect.right()
        {
            return self.fit_detail(ctx, text, rect.right() - text.pos.x);
        }
        if !text.galley.elided && !title.ends_with('…') {
            return None;
        }
        let at = text.pos + text.galley.size() * 0.5;
        if let Some((rect, legend)) = self.keys.iter().find(|(r, _)| r.contains(at)) {
            if text.galley.elided {
                let short = &self.commands.get(title)?.cap;
                return fit_label(ctx, text, short, job.wrap.max_width);
            }
            return fit_label(ctx, text, legend, rect.width() - 6.);
        }
        let prefix = title.strip_suffix('…')?;
        let (_, rect, panel) = self.tabs.iter().find(|(id, r, _)| *id == self.viewport && r.contains(at))?;
        let source = panel.title();
        let full = super::tr_ctx("dock", source);
        if !full.starts_with(prefix) || full == title {
            return None;
        }
        let width = rect.width() - 6.;
        let mut fitted = layout(ctx, text, full, width).or_else(|| fit_label(ctx, text, I18N.get(lang(), "tab", source)?, width))?;
        fitted.pos.x = rect.center().x - fitted.galley.size().x * 0.5;
        Some(fitted)
    }
}

fn initials(name: &str) -> String {
    name.split_whitespace().filter_map(|word| word.chars().find(|c| c.is_alphanumeric())).take(2).flat_map(char::to_uppercase).collect()
}

fn fit_label(ctx: &Context, text: &TextShape, label: &str, width: f32) -> Option<TextShape> {
    layout(ctx, text, label, width).or_else(|| layout(ctx, text, &label.chars().take(2).collect::<String>(), width))
}

fn layout(ctx: &Context, text: &TextShape, label: &str, width: f32) -> Option<TextShape> {
    if label.is_empty() {
        return None;
    }
    let first = text.galley.job.sections.first()?;
    let galley = ctx.fonts_mut(|fonts| fonts.layout_job(egui::text::LayoutJob::single_section(label.to_owned(), first.format.clone())));
    (galley.size().x <= width).then(|| TextShape { galley, ..text.clone() })
}

impl egui::Plugin for CompactLabels {
    fn debug_name(&self) -> &'static str {
        "filmcraft.compact_labels"
    }
    fn on_end_pass(&mut self, ui: &mut egui::Ui) {
        self.viewport = ui.ctx().viewport_id();
    }
    fn output_hook(&mut self, ctx: &Context, output: &mut egui::FullOutput) {
        if super::code(lang()) != "mn" {
            return;
        }
        self.keys.clear();
        self.details = None;
        if !self.commands.is_empty()
            && let Some(tree) = craft::ui::runtime::windows::WindowHost::of(ctx).access_tree_view(self.viewport)
        {
            // With many bindings, the link list extends above and below the key grid.
            // Bound it by the search field and the command table, respecting dialog margins.
            let mut right = None;
            let mut top = None;
            let mut bottom = f32::INFINITY;
            self.keys.extend(tree.keys().into_iter().filter_map(|node| {
                let key = tree.key_of(node)?;
                if key == "shortcuts.ok" {
                    right = Some(tree.bounds_of(node)?.right());
                }
                if key == "shortcuts.search" {
                    top = Some(tree.bounds_of(node)?.bottom());
                }
                if key.starts_with("shortcuts.row.") {
                    bottom = bottom.min(tree.bounds_of(node)?.top());
                }
                let name = key.strip_prefix("shortcuts.key.")?;
                let legend = match name {
                    "PageUp" => "Pg↑",
                    "PageDown" => "Pg↓",
                    "Delete" => "Del",
                    _ => "",
                };
                Some((tree.bounds_of(node)?, legend))
            }));
            if let Some(right) = right
                && let Some(mut rect) = self.keys.iter().map(|(r, _)| *r).reduce(Rect::union)
            {
                rect.min.x = rect.max.x;
                rect.max.x = right;
                rect.min.y = top.unwrap_or(rect.min.y);
                if bottom.is_finite() {
                    rect.max.y = bottom;
                }
                self.details = Some(rect);
            }
        }
        for item in &mut output.shapes {
            if let Some(fitted) = self.fit(ctx, &item.shape) {
                item.shape = fitted;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, FontId, Pos2, epaint::ClippedShape};

    #[test]
    fn cached_tab_is_fitted_without_changing_the_original_or_other_viewports() {
        let _turn = crate::i18n::tests::English::hold();
        let ctx = Context::default();
        crate::i18n::set_lang(&ctx, crate::i18n::code_lang("mn").unwrap());
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let galley = ui.painter().layout_no_wrap("Төс…".into(), FontId::proportional(13.), Color32::WHITE);
            let shape = TextShape::new(Pos2::new(12., 8.), galley, Color32::WHITE);
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(60., 32.));
            let cached = Shape::PaintChunk(vec![ClippedShape::new(rect, shape.clone())].into());
            let mut labels = CompactLabels::default();
            labels.tabs(std::iter::once((ViewportId::ROOT, rect, PanelKind::Project)));
            labels.tabs(std::iter::empty());
            let Some(Shape::PaintChunk(items)) = labels.fit(&ctx, &cached) else { panic!("expected a fitted tab") };
            let Shape::Text(fitted) = &items[0].shape else { panic!("expected a text label") };
            assert_eq!(fitted.galley.text(), "Төсөл");
            assert!(rect.contains_rect(fitted.visual_bounding_rect()));
            assert_eq!(shape.galley.text(), "Төс…");
            labels.viewport = ViewportId::from_hash_of("other");
            assert!(labels.fit(&ctx, &cached).is_none());
        });
        output.textures_delta.clear();
    }
}
