//! The drag-or-type number field the zoom bar and track sliders' settings use (FilmCraft's old hot number).

use super::Tokens;
use egui::{Response, Sense, Stroke, Ui, pos2, vec2};

/// Give a widget an explicit accessible name without changing its visible hint text.
///
/// `egui_kittest` 0.37 hard-fails visible input roles that have neither a label nor a placeholder.
/// Text fields that sit beside a drawn label (or that have no room for a placeholder) still need a
/// stable name for screen readers and `get_by_label`.
pub fn accessible_name(response: Response, name: impl Into<String>) -> Response {
    let name = name.into();
    if response.ctx.has_accesskit_node(response.id) {
        response.ctx.accesskit_node_builder(response.id, |node| {
            if node.label().is_none_or(|label| label.trim().is_empty()) {
                node.set_label(name);
            }
        });
    }
    response
}

/// Numeric formatting and theme context for a [`hot_number`] field.
///
/// Grouping the related knobs keeps the widget's call sites readable and below the argument-count
/// limit; the fields are exactly the values the hot-number editor and drag handling need.
pub struct HotNumberOptions<'a> {
    /// Value change per dragged point at the normal modifier setting.
    pub speed: f64,
    /// Inclusive value bounds used when committing a drag or a typed calculation.
    pub range: (f64, f64),
    /// Digits after the decimal point in the displayed value.
    pub decimals: usize,
    /// Unit text drawn after the value and stripped from typed expressions.
    pub suffix: &'a str,
    /// Theme tokens for the hot-text colours.
    pub tokens: &'a Tokens,
}

impl<'a> HotNumberOptions<'a> {
    /// Const constructor grouping speed, range, decimals, suffix and theme tokens; it performs no validation.
    pub const fn new(speed: f64, range: (f64, f64), decimals: usize, suffix: &'a str, tokens: &'a Tokens) -> Self {
        Self { speed, range, decimals, suffix, tokens }
    }
}

/// Premiere "hot text": a blue number you drag horizontally to scrub, click to type a number or a calculation. The text editor accepts only digits and one decimal point while typing.
pub fn hot_number_numeric(ui: &mut Ui, label: &str, id: egui::Id, value: f64, options: HotNumberOptions<'_>) -> (Response, Option<f64>) {
    let editing_id = id.with("editing");
    let mut editing: Option<String> = ui.data(|d| d.get_temp(editing_id));
    if let Some(buf) = editing.as_mut() {
        return hot_number_editor(ui, label, id, value, options.range, options.suffix, buf, true);
    }
    hot_number_display(ui, id, value, options)
}

/// The single-line text editor shown after a click on a hot number.
#[allow(clippy::too_many_arguments)]
fn hot_number_editor(
    ui: &mut Ui,
    label: &str,
    id: egui::Id,
    value: f64,
    range: (f64, f64),
    suffix: &str,
    buf: &mut String,
    numeric_only: bool,
) -> (Response, Option<f64>) {
    let editing_id = id.with("editing");
    let edit_id = id.with("edit");
    let select_all_id = id.with("select-all");
    arrows_start_from_the_end(ui, edit_id, buf);
    if numeric_only {
        normalize_numeric_draft(ui, edit_id, buf, range);
    }
    // Up/Down step the typed value and commit it, leaving it selected (before the `TextEdit` sees the key)
    let stepped = step_typed_value(ui, edit_id, buf, value, range, suffix);
    let r = accessible_name(ui.add(egui::TextEdit::singleline(buf).id(edit_id).char_limit(32).desired_width(56.0).font(Tokens::ui(12.0))), label);
    if numeric_only {
        normalize_numeric_draft(ui, edit_id, buf, range);
    }
    let mut out = stepped;
    if r.lost_focus() {
        // the field's own unit can be typed anywhere; calc ignores the common ones
        let typed = if suffix.trim().is_empty() { buf.clone() } else { buf.replace(suffix.trim(), "") };
        if let Some(v) = super::calc::eval(&typed, value) {
            out = Some(v.clamp(range.0, range.1));
        }
        ui.data_mut(|d| d.remove::<String>(editing_id));
    } else {
        let b = buf.clone();
        ui.data_mut(|d| d.insert_temp(editing_id, b));
        // select the whole value once the field has focus (egui collapses a selection to a caret
        // in a field that does not have it yet), so typing replaces it as in Premiere
        let focused = holds_focus(&r);
        let selected_now = focused && ui.data_mut(|d| d.remove_temp::<bool>(select_all_id)).is_some();
        if selected_now {
            let mut st = egui::text_edit::TextEditState::load(ui.ctx(), edit_id).unwrap_or_default();
            st.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(buf.chars().count()))));
            st.store(ui.ctx(), edit_id);
        }
        // the focus and the selection show on the next frame, which nothing else would trigger
        if !focused || selected_now {
            ui.ctx().request_repaint();
        }
        // only until it has focus: `request_focus` resets the field's focus-lock filter, and the
        // arrow keys would then move focus out of the field (committing it) instead of the caret
        if !focused {
            r.request_focus();
        }
    }
    (r, out)
}

/// Keep a numeric-only draft valid before stepping and after text input, preserving the cursor
/// when characters that cannot be committed are removed.
fn normalize_numeric_draft(ui: &Ui, edit_id: egui::Id, buf: &mut String, range: (f64, f64)) {
    let before: String = buf.chars().map(|c| if c == ',' { '.' } else { c }).collect();
    let cursor =
        egui::text_edit::TextEditState::load(ui.ctx(), edit_id).and_then(|st| st.cursor.char_range().map(|r| usize::from(r.primary.index))).unwrap_or(0);
    let mut decimal_seen = false;
    let mut kept = String::with_capacity(before.len());
    let mut kept_before_cursor = 0usize;
    for (i, ch) in before.chars().enumerate() {
        let ok = if ch.is_ascii_digit() {
            true
        } else if ch == '.' && !decimal_seen {
            decimal_seen = true;
            true
        } else {
            ch == '-' && range.0 < 0.0 && kept.is_empty()
        };
        if ok {
            if i < cursor {
                kept_before_cursor += 1;
            }
            kept.push(ch);
        }
    }
    if kept != *buf {
        *buf = kept;
        if let Some(mut st) = egui::text_edit::TextEditState::load(ui.ctx(), edit_id) {
            st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(kept_before_cursor))));
            st.store(ui.ctx(), edit_id);
        }
    }
}

/// Up/Down in a hot number's text field step the typed value as Premiere does: by 1, or by the last
/// shown digit when the range is narrow (Exposure steps 0.01); Shift is x10 and Command x0.1, the
/// drag multipliers. The new value replaces the text, stays selected (typing still replaces it) and
/// is returned to be applied. The keys are consumed so the `TextEdit` does not move its caret.
/// Call before drawing the `TextEdit` with id `edit_id` that holds `buf`.
fn step_typed_value(ui: &Ui, edit_id: egui::Id, buf: &mut String, value: f64, range: (f64, f64), suffix: &str) -> Option<f64> {
    let mut direction = 0.0;
    let mut mult = 1.0;
    ui.input_mut(|i| {
        // Shift wins over Command, as in the drag. The modifiers are those of the key press
        // itself, so a Shift+Command press is consumed and gets the Shift multiplier.
        for (key, dir) in [(egui::Key::ArrowUp, 1.0), (egui::Key::ArrowDown, -1.0)] {
            let mods = i
                .events
                .iter()
                .find_map(|e| match e {
                    egui::Event::Key { key: k, pressed: true, modifiers, .. } if *k == key => Some(*modifiers),
                    _ => None,
                })
                .unwrap_or(i.modifiers);
            let m = if mods.shift {
                10.0
            } else if mods.command {
                0.1
            } else {
                1.0
            };
            if direction == 0.0 && i.consume_key(mods, key) {
                direction = dir;
                mult = m;
            }
        }
    });
    if direction == 0.0 {
        return None;
    }
    let typed = if suffix.trim().is_empty() { buf.trim().to_owned() } else { buf.trim().replace(suffix.trim(), "") };
    let current = super::calc::eval(&typed, value).filter(|v| v.is_finite())?;
    // the last shown digit: of a plain typed number as typed; of a calculation, of its result
    let shown = if typed.trim().parse::<f64>().is_ok() {
        typed.trim().split_once('.').map_or(0, |(_, f)| f.chars().filter(char::is_ascii_digit).count()).min(6)
    } else {
        let r = format!("{current:.6}");
        r.split_once('.').map_or(0, |(_, f)| f.trim_end_matches('0').len())
    };
    let narrow = (range.1 - range.0).abs() <= 10.0;
    let base = if narrow { 10f64.powi(-(shown as i32)) } else { 1.0 };
    let step = base * mult;
    // the step is a power of ten; up to seven digits, so Command keeps a tenth of a sixth digit
    let step_digits = (-step.log10()).round().clamp(0.0, 7.0) as usize;
    let decimals = shown.max(step_digits);
    let text = format!("{:.decimals$}", (current + direction * step).clamp(range.0, range.1));
    let new = text.parse::<f64>().ok()?;
    let len = text.chars().count();
    *buf = text;
    let mut st = egui::text_edit::TextEditState::load(ui.ctx(), edit_id).unwrap_or_default();
    st.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(len))));
    st.store(ui.ctx(), edit_id);
    // at the edge of the range the value does not change: nothing to apply
    ((new - value).abs() > f64::EPSILON).then_some(new)
}

/// Whether a field has keyboard focus, also while the window is in the background: `has_focus` is
/// false then, as it is between control-channel inputs.
fn holds_focus(r: &Response) -> bool {
    r.ctx.memory(|m| m.has_focus(r.id))
}

/// Left/Right on a field's whole selected value start from its last digit: egui would jump to the
/// start. Call before drawing the `TextEdit` with id `edit_id` that holds `text`.
fn arrows_start_from_the_end(ui: &Ui, edit_id: egui::Id, text: &str) {
    let arrow = ui.input(|i| i.modifiers.is_none() && (i.key_pressed(egui::Key::ArrowLeft) || i.key_pressed(egui::Key::ArrowRight)));
    if arrow && let Some(mut st) = egui::text_edit::TextEditState::load(ui.ctx(), edit_id) {
        let len = text.chars().count();
        let all = [egui::text::CCursor::new(0), egui::text::CCursor::new(len)];
        if len > 0 && st.cursor.char_range().is_some_and(|c| c.sorted_cursors() == all) {
            st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(len))));
            st.store(ui.ctx(), edit_id);
        }
    }
}

/// The painted, draggable value shown while the field is not in text-edit mode.
fn hot_number_display(ui: &mut Ui, id: egui::Id, value: f64, options: HotNumberOptions<'_>) -> (Response, Option<f64>) {
    let HotNumberOptions { speed, range, decimals, suffix, tokens: t } = options;
    let text = format!("{value:.decimals$}{suffix}");
    let galley = ui.painter().layout_no_wrap(text, Tokens::ui(12.0), t.hot_text);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + vec2(4.0, 4.0), Sense::click_and_drag());
    let col = if resp.hovered() || resp.dragged() { t.accent_hover } else { t.hot_text };
    ui.painter().galley_with_override_text_color(rect.min + vec2(2.0, 2.0), galley, col);
    if resp.hovered() || resp.dragged() {
        crate::panels::timeline::scrollbars::slider_cursor(ui.ctx(), egui::CursorIcon::ResizeHorizontal);
        let y = rect.max.y - 1.0;
        ui.painter().line_segment([pos2(rect.min.x + 2.0, y), pos2(rect.max.x - 2.0, y)], Stroke::new(1.0, col.gamma_multiply(0.6)));
    }
    let mut out = None;
    if resp.dragged() {
        let dx = resp.drag_delta().x as f64;
        let mult = hot_number_drag_multiplier(ui);
        let nv = (value + dx * speed * mult).clamp(range.0, range.1);
        if (nv - value).abs() > f64::EPSILON {
            out = Some(nv);
        }
    }
    if resp.clicked() {
        ui.data_mut(|d| {
            d.insert_temp(id.with("editing"), format!("{value:.decimals$}"));
            d.insert_temp(id.with("select-all"), true);
        });
        ui.ctx().request_repaint();
    }
    (resp, out)
}

/// Drag sensitivity: Shift ×10, Command ×0.1, otherwise ×1. Typed values are unaffected.
fn hot_number_drag_multiplier(ui: &Ui) -> f64 {
    ui.input(|i| {
        if i.modifiers.shift {
            10.0
        } else if i.modifiers.command {
            0.1
        } else {
            1.0
        }
    })
}

#[cfg(test)]
mod tests {
    use super::hot_number_editor;

    #[test]
    fn hot_number_editor_limits_pasted_text_before_processing() {
        let ctx = egui::Context::default();
        let id = egui::Id::unique("bounded-hot-number");
        let mut buf = String::new();
        let mut draw = |events: Vec<egui::Event>| {
            let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                hot_number_editor(ui, "Value", id, 0.0, (0.0, 1000.0), "", &mut buf, false);
            });
            output.textures_delta.clear();
        };
        draw(Vec::new());
        draw(vec![egui::Event::Paste("9".repeat(1000))]);
        assert_eq!(buf.len(), 32, "the TextEdit cap applies before numeric input is processed");
    }

    #[test]
    fn numeric_only_up_step_normalizes_invalid_draft_before_stepping() {
        let ctx = egui::Context::default();
        let id = egui::Id::unique("numeric-only-step");
        let mut buf = "1+2".to_string();
        let mut stepped = None;
        ctx.run_ui(
            egui::RawInput {
                events: vec![egui::Event::Key { key: egui::Key::ArrowUp, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }],
                ..Default::default()
            },
            |ui| {
                let (_, value) = hot_number_editor(ui, "Value", id, 12.0, (0.0, 100.0), "", &mut buf, true);
                stepped = value;
            },
        )
        .textures_delta
        .clear();
        assert_eq!(buf, "13");
        assert_eq!(stepped, Some(13.0));
    }
}
