//! Read-only transcript equations; no shape, workbook command, link or TeX interpreter is created.
use super::equation;
use super::math::{self, Face, Item, MathList};
use egui::{Color32, Role, Sense, TextStyle, Ui, Vec2, WidgetInfo, vec2};
use std::{collections::HashMap, sync::Arc};

const TOO_LARGE: &str = "This equation is too large to draw.";
const MAX_PAINTED: usize = 128;

// Remember cheap intrinsic sizes (and failures) separately from the much larger glyph/path
// lists. Visiting an old equation for scroll geometry does not pin its paint data.
#[derive(Default)]
struct Layouts {
    background: Option<Color32>,
    sizes: HashMap<Box<str>, (bool, Result<Vec2, &'static str>)>,
    painted: HashMap<Box<str>, (bool, Arc<MathList>)>,
}

impl egui::cache::CacheTrait for Layouts {
    fn len(&self) -> usize {
        self.sizes.len() + self.painted.len()
    }

    fn update(&mut self) {
        self.sizes.retain(|_, (used, _)| std::mem::take(used));
        self.painted.retain(|_, (used, _)| std::mem::take(used));
    }
}

impl Layouts {
    /// For a new row near the viewport, measure once and pass its list straight to the
    /// painter if the allocated rectangle is actually visible.
    fn measure(&mut self, src: &str, bg: Color32, near: bool) -> Result<(Option<Vec2>, Option<Arc<MathList>>), &'static str> {
        if src.len() > math::MAX_SOURCE_BYTES {
            return Err(TOO_LARGE);
        }
        if self.background != Some(bg) {
            self.painted.clear(); // contrast depends on the background, dimensions do not
            self.background = Some(bg);
        }
        if near && self.painted.len() >= MAX_PAINTED && !self.painted.contains_key(src) && self.painted.values().all(|(used, _)| *used) {
            return Err("Too many equations to preview.");
        }
        if let Some((used, size)) = self.sizes.get_mut(src) {
            *used = true;
            return size.map(|s| (Some(s), None));
        }
        if !near {
            return Ok((None, None));
        }
        let result = prepare(src, bg).map(Arc::new);
        let size = result.as_ref().map(|l| vec2(l.width, l.total_height())).map_err(|e| *e);
        // More than the maximum 32 previews × 160 retained messages in a transcript.
        if self.sizes.len() < 8192 {
            self.sizes.insert(src.into(), (true, size));
        }
        Ok((Some(size?), Some(result?)))
    }

    fn for_paint(&mut self, src: &str, bg: Color32, fresh: Option<Arc<MathList>>) -> Result<Arc<MathList>, &'static str> {
        if let Some((used, list)) = self.painted.get_mut(src) {
            *used = true;
            return Ok(list.clone());
        }
        if self.painted.len() >= MAX_PAINTED {
            // Earlier this pass only painted rows were pinned, never offscreen measurements.
            let key = self.painted.iter().find(|(_, (used, _))| !*used).map(|(key, _)| key.clone()).ok_or("Too many equations to preview.")?;
            self.painted.remove(&key);
        }
        let list = match fresh {
            Some(list) => list,
            None => Arc::new(prepare(src, bg)?),
        };
        self.painted.insert(src.into(), (true, list.clone()));
        Ok(list)
    }
}

fn prepare(src: &str, bg: Color32) -> Result<MathList, &'static str> {
    // This is the workbook's guarded layout entry point (size, nesting, macro and matrix caps).
    let mut list = math::layout(src).map_err(|_| "This equation could not be laid out.")?;
    if list.items.is_empty() || list.width <= 0.0 || list.total_height() <= 0.0 {
        return Err("This equation has no visible content.");
    }
    // A workbook object can be inspected at any zoom. A chat pane is much smaller: bound the
    // glyph atlas and polygon work separately, including source that hides a large glyph's box.
    if list.items.len() > 1024 {
        return Err(TOO_LARGE);
    }
    let mut commands = 0;
    for item in &mut list.items {
        let ink = match item {
            Item::Glyph(g) => {
                let size = if matches!(g.face, Face::Large(_)) { g.height + g.depth } else { g.size };
                if size > 12.0 {
                    return Err(TOO_LARGE);
                }
                &mut g.color
            }
            Item::Rule(rule) => &mut rule.color,
            Item::Path(path) => {
                commands += path.commands.len();
                if path.commands.len() > 192 || commands > 2048 {
                    return Err(TOO_LARGE);
                }
                &mut path.color
            }
        };
        if ink.is_some_and(|[r, g, b]| contrast(Color32::from_rgb(r, g, b), bg) < 4.5) {
            *ink = None; // Fall back to the theme's text colour, including in high contrast.
        }
    }
    Ok(list)
}

/// Display math occupies its own row, centred at the transcript's text scale.
pub(super) fn show(ui: &mut Ui, src: &str) -> Result<(), &'static str> {
    draw(ui, src, true)
}

/// A natural-width, read-only widget for an inline run in a horizontal wrapping layout.
pub(super) fn inline(ui: &mut Ui, src: &str) -> Result<(), &'static str> {
    draw(ui, src, false)
}

fn draw(ui: &mut Ui, src: &str, display: bool) -> Result<(), &'static str> {
    let bg = ui.visuals().panel_fill;
    let body = TextStyle::Body.resolve(ui.style()).size;
    let em = body * if display { 1.25 } else { 1.0 };
    let pad = body * if display { 0.5 } else { 0.12 };
    let available = (if display { ui.available_width() } else { ui.max_rect().width() }).min(body * 100.0);
    let height_limit = body * if display { 14.0 } else { 5.0 };
    // An inline run may wrap onto the next row; include its possible position before
    // deciding an unmeasured equation is safely outside the viewport.
    let cursor = ui.cursor();
    let last_top = if display { cursor.top() } else { cursor.bottom() + ui.spacing().item_spacing.y };
    let clip = ui.clip_rect();
    let near = ui.is_visible() && cursor.top() <= clip.bottom() && last_top + height_limit + 1.0 >= clip.top();
    let (known, fresh) = ui.memory_mut(|m| m.caches.cache::<Layouts>().measure(src, bg, near))?;
    // A never-seen offscreen row gets a one-line estimate until it approaches the viewport.
    // Once measured, even an evicted list keeps its natural width and height while scrolling.
    let size = known.unwrap_or_else(|| vec2((src.chars().take(32).count() as f32 * 0.5).min((available - 2.0 * pad) / em).max(0.1), 1.0));
    let scale = em.min((available - 2.0 * pad) / size.x).min((height_limit - 2.0 * pad) / size.y);
    // A long line must never expand the dock, nor appear to succeed as a strip of unreadable dots.
    if scale < body * 0.8 {
        return Err("This equation does not fit in the preview.");
    }
    let ink_size = size * scale;
    let width = if display { available } else { (ink_size.x + 2.0 * pad).min(available) };
    let height = (ink_size.y + 2.0 * pad).max(ui.text_style_height(&TextStyle::Body));
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Math, true, src));
    response.on_hover_text(src);
    if ui.is_rect_visible(rect) {
        let list = ui.memory_mut(|m| m.caches.cache::<Layouts>().for_paint(src, bg, fresh))?;
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0.0, bg);
        equation::paint_at(&painter, rect.center() - ink_size / 2.0, &list, ui.visuals().text_color(), scale);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::cache::CacheTrait as _;

    #[test]
    fn scrolling_past_a_full_view_keeps_its_geometry_but_admits_the_new_reply() {
        let bg = Color32::WHITE;
        let mut layouts = Layouts::default();
        let mut older = Vec::new();
        for i in 0..MAX_PAINTED {
            let src = format!("x_{i}");
            let (size, fresh) = layouts.measure(&src, bg, true).unwrap();
            layouts.for_paint(&src, bg, fresh).unwrap();
            older.push((src, size.unwrap()));
        }
        for _ in 0..2 {
            layouts.update();
            for (src, original) in &older {
                let (size, fresh) = layouts.measure(src, bg, false).unwrap();
                assert_eq!(size, Some(*original));
                assert!(fresh.is_none());
            }
            // A never-seen offscreen source does not invoke the parser, even for invalid input.
            assert!(matches!(layouts.measure("x^{", bg, false), Ok((None, None))));
            let (_, fresh) = layouts.measure("a+b", bg, true).unwrap();
            assert!(layouts.for_paint("a+b", bg, fresh).is_ok());
            assert!(layouts.painted.len() <= MAX_PAINTED);
        }
    }
}
fn luminance(c: Color32) -> f32 {
    let lin = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

/// WCAG 2 contrast ratio between two opaque colours (1 to 21).
fn contrast(a: Color32, b: Color32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}
