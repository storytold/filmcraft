//! Synchronized script rows, setup thumbnails, candles, and mark interactions.

use super::{
    Action, Align2, Arc, CANDLE_CAP_H, Color32, FilmcraftApp, HashMap, ItemId, Rect, SLATE_GAP, ScriptColor, ScriptDocument, ScriptLine, ScriptTake, Sense,
    Stroke, TAKE_HEADER_H, TAKE_NUMBER_H, Tick, Tokens, candle_row_bounds, coverage_rows, first_visible, json, pos2, recovery, row_layout, script_color,
    select_line, selected_range, selected_take_lines, shift_click, thumbnail_height, thumbnail_width, toggle_offscreen, vec2,
};

struct TakeBox {
    full_label: String,
    text: Arc<egui::Galley>,
    width: f32,
    column_width: f32,
}

impl TakeBox {
    fn measure(app: &FilmcraftApp, ui: &egui::Ui, take: &ScriptTake, ordinal: usize, candle_column: f32) -> Self {
        let full_label = take
            .source
            .and_then(|id| super::practice::source_session(app, id).project.item(id))
            .and_then(|item| item.metadata.get("Take"))
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map_or_else(|| (ordinal + 1).to_string(), str::to_owned);
        let visible = full_label.chars().take(2).collect();
        let text = ui.painter().layout_job(egui::text::LayoutJob::simple_singleline(visible, Tokens::ui(9.5), app.tokens.text));
        let width = (text.size().x.ceil() + 5.0).max(16.0_f32.min(candle_column - 2.0));
        Self { full_label, text, width, column_width: candle_column.max(width + 2.0) }
    }
}

struct SlateHeader<'a> {
    take_boxes: Vec<TakeBox>,
    id: u64,
    slate: &'a filmcraft_project::ScriptSlate,
    outline: Color32,
    pin_offset: f32,
    first_column: usize,
    center_x: f32,
    start_index: usize,
    source: Option<ItemId>,
    source_time: Option<Tick>,
    source_name: &'a str,
    last_take: &'a ScriptTake,
    display_take: &'a ScriptTake,
}

fn pin_visible_headers(state: &super::ScriptUi, headers: &mut [SlateHeader<'_>], viewport: Rect, indices: &HashMap<u64, usize>, tops: &[f32], width: f32) {
    if !state.keep_thumbnails_visible {
        return;
    }
    // Work in scroll-content coordinates. At the end of coverage the header and numbers scroll away with the last candle.
    let pinned = viewport.min.y + thumbnail_height(width) + TAKE_HEADER_H;
    for header in headers {
        let visible_end = header
            .slate
            .takes
            .iter()
            .filter_map(|take| coverage_rows(state, take, indices))
            .filter(|&(start, end)| tops[start] < viewport.max.y && tops[end + 1] > viewport.min.y)
            .map(|(_, end)| tops[end + 1])
            .reduce(f32::max);
        if let Some(bottom) = visible_end {
            header.pin_offset = (pinned.min(bottom) - tops[header.start_index]).max(0.0);
        }
    }
}

enum ProjectDropTarget {
    Rebind(u64),
    Thumbnail { slate: u64, start: u64, end: u64 },
}

pub(super) fn content(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, doc: &Arc<ScriptDocument>, actions: &mut Vec<Action>) {
    let t = app.tokens;
    let thumb_w = thumbnail_width(&app.ui.script);
    let margins = super::layout::Margins::new(app, ui, rect.width());
    let (text_inset, left_w) = (margins.left, margins.right);
    row_layout(app, ui, doc, left_w, text_inset);
    let column_width = app.ui.script.take_column_width();
    let line_indices: HashMap<u64, usize> = doc.lines.iter().enumerate().map(|(index, line)| (line.id.0, index)).collect();
    // A coverage trim keeps annotations in the model, but a previously selected or
    // dragged mark must stop being interactive as soon as its row is hidden.
    let visible_mark = |take_id: u64, mark_id: u64| {
        doc.take(filmcraft_project::ScriptTakeId(take_id)).is_some_and(|take| {
            let Some((&start, &end)) = line_indices.get(&take.start_line.0).zip(line_indices.get(&take.end_line.0)) else { return false };
            take.marks.iter().any(|mark| mark.id.0 == mark_id && line_indices.get(&mark.line.0).is_some_and(|row| (start..=end).contains(row)))
        })
    };
    if app.ui.script.selected_mark.is_some_and(|mark| app.ui.script.selected_take.is_none_or(|take| !visible_mark(take, mark))) {
        app.ui.script.selected_mark = None;
    }
    if app.ui.script.drag_mark.is_some_and(|(take, mark)| !visible_mark(take, mark)) {
        app.ui.script.drag_mark = None;
        app.ui.script.drag_mark_target = None;
    }
    // Script text, setup thumbnails and candles share one canvas. The wrap margin only
    // controls text layout; it is not a clipping boundary for setups.
    let canvas = rect;
    let columns: Vec<_> = doc
        .slates
        .iter()
        .flat_map(|slate| {
            let outline = outline_color(app, slate.outline_color);
            if slate.takes.is_empty() { vec![(slate.id.0, None, outline)] } else { slate.takes.iter().map(|take| (slate.id.0, Some(take), outline)).collect() }
        })
        .collect();
    // Setups have their own starting position so moving a ruler only reflows the text.
    let take_origin = margins.setup_origin;
    let mut first_column = 0;
    let mut next_group_x = 0.0;
    let mut take_left = 0.0_f32;
    let mut take_right = 0.0_f32;
    let mut column_centers = Vec::with_capacity(columns.len());
    let mut slate_headers = Vec::new();
    for slate in &doc.slates {
        let count = slate.takes.len().max(1);
        let take_boxes: Vec<_> = slate.takes.iter().enumerate().map(|(ordinal, take)| TakeBox::measure(app, ui, take, ordinal, column_width)).collect();
        let candles_width = take_boxes.iter().map(|b| b.column_width).sum::<f32>().max(column_width);
        let group_width = candles_width.max(thumb_w + 8.0);
        let preview_x = if app.ui.script.drag_slate == Some(slate.id.0) { app.ui.script.drag_slate_delta.x } else { 0.0 };
        let default_center = super::practice::example_lane(app, slate.id.0)
            .map_or(take_origin + next_group_x + group_width * 0.5, |lane| left_w + thumb_w * 0.5 + lane as f32 * (thumb_w + SLATE_GAP));
        let center_x = slate.thumbnail_x.map_or(default_center, |x| x * canvas.width()) + preview_x;
        take_right = take_right.max(center_x + group_width * 0.5 + SLATE_GAP);
        let mut candle_left = center_x - candles_width * 0.5;
        take_left = take_left.min(center_x - candles_width.max(thumb_w) * 0.5);
        if take_boxes.is_empty() {
            column_centers.push(center_x);
        }
        for take_box in &take_boxes {
            column_centers.push(candle_left + take_box.column_width * 0.5);
            candle_left += take_box.column_width;
        }
        if let (Some(last_take), Some(first_candle_index)) = (
            slate.takes.last(),
            slate
                .takes
                .iter()
                .filter_map(|take| {
                    let preview = if app.ui.script.drag_endpoint == Some((take.id.0, true)) {
                        app.ui.script.drag_target.and_then(|index| doc.lines.get(index)).map_or(take.start_line, |line| line.id)
                    } else {
                        take.start_line
                    };
                    line_indices.get(&preview.0).copied()
                })
                .min(),
        ) {
            let start_index = slate.thumbnail_line.and_then(|line| line_indices.get(&line.0).copied()).unwrap_or(first_candle_index);
            let display_take = slate.takes.iter().find(|take| app.ui.script.selected_take == Some(take.id.0)).or_else(|| slate.takes.first());
            slate_headers.push(SlateHeader {
                take_boxes,
                id: slate.id.0,
                slate,
                outline: outline_color(app, slate.outline_color),
                pin_offset: 0.0,
                first_column,
                center_x,
                start_index,
                source: display_take.and_then(|take| take.source),
                source_time: display_take.and_then(|take| take.thumbnail_time.or_else(|| doc.first_visible_mark_time(take))),
                source_name: display_take.map_or("", |take| take.source_name.as_str()),
                last_take,
                display_take: display_take.unwrap_or(last_take),
            });
        }
        first_column += count;
        next_group_x += group_width + SLATE_GAP;
    }
    let max_scroll = (take_right - canvas.width()).max(0.0);
    let scroll_span = max_scroll - take_left;
    app.ui.script.take_scroll = if app.ui.script.take_scroll.is_finite() { app.ui.script.take_scroll.clamp(take_left, max_scroll) } else { 0.0 };
    let canvas = Rect::from_min_max(pos2(rect.min.x, rect.min.y + 16.0), rect.max);
    let body = if scroll_span > 0.0 { Rect::from_min_max(canvas.min, pos2(canvas.max.x, canvas.max.y - 18.0)) } else { canvas };
    let slider_r = Rect::from_min_max(pos2(canvas.min.x, body.max.y + 2.0), pos2(canvas.max.x, canvas.max.y - 2.0));
    if slider_r.width() > 48.0 && scroll_span > 0.0 {
        take_scrollbar(app, ui, slider_r, canvas.width(), take_left, scroll_span);
    }
    margin_ruler(app, ui, Rect::from_min_max(rect.min, pos2(rect.max.x, canvas.min.y)), &margins);
    if body.height() < 20.0 {
        return;
    }
    let (pointer, alt_pressed, primary_down, released) = ui.input(|input| {
        (input.pointer.hover_pos(), input.modifiers.alt && input.pointer.primary_pressed(), input.pointer.primary_down(), input.pointer.any_released())
    });
    if alt_pressed && let Some(pointer) = pointer.filter(|pointer| body.contains(*pointer)) {
        app.ui.script.lasso_start = Some(pointer);
        app.ui.script.lasso_end = Some(pointer);
    }
    if app.ui.script.lasso_start.is_some()
        && primary_down
        && let Some(pointer) = pointer
    {
        app.ui.script.lasso_end = Some(pointer);
        ui.ctx().request_repaint();
    }
    let empty_canvas = ui.interact(body, egui::Id::unique("script.emptyCanvas"), Sense::click());
    app.auto.add("script.emptyCanvas", empty_canvas.rect, "Clear script selection");
    let mut scroll_ui = ui.new_child(egui::UiBuilder::new().max_rect(body));
    let project_drag = crate::panels::dragged_project_item(ui).is_some();
    let mut canvas_drop = None;
    let mut clicked_mark = None;
    let mut clicked_candle = None;
    let mut foreground_click = false;
    let mut take_click = false;
    let selecting_section = app.ui.script.lasso_start.is_some();
    let mut scroll_origin = body.min.y;
    let range = selected_range(doc, app.ui.script.selected_lines);
    let tops = app.ui.script.row_tops.clone();
    egui::ScrollArea::vertical()
        .id_salt(("script.rows", Arc::as_ptr(&app.session.project_instance) as usize, app.ui.script.item))
        .auto_shrink([false, false])
        .show_viewport(&mut scroll_ui, |ui, viewport| {
            let total = tops.last().copied().unwrap_or_default();
            ui.set_height(total);
            let base_y = ui.max_rect().top();
            scroll_origin = base_y;
            pin_visible_headers(&app.ui.script, &mut slate_headers, viewport, &line_indices, &tops, thumb_w);
            let start = first_visible(&tops, viewport.min.y).min(doc.lines.len());
            let end = first_visible(&tops, viewport.max.y).saturating_add(2).min(doc.lines.len());
            // A Project drag belongs to its source widget, so ordinary widget hover is
            // suppressed. Hit-test the whole canvas, including the open take columns.
            let project_drop_row = pointer
                .filter(|_| project_drag && ui.rect_contains_pointer(body) && !doc.lines.is_empty())
                .map(|pointer| first_visible(&tops, (pointer.y - base_y).max(0.0)).min(doc.lines.len() - 1));
            let object_drop = pointer.filter(|_| project_drop_row.is_some()).and_then(|pointer| {
                project_object_drop_target(app, pointer, body, base_y, &slate_headers, &columns, &column_centers, &line_indices, &tops, thumb_w)
            });
            if let Some((object, target)) = &object_drop {
                ui.painter().rect_stroke(target.intersect(body), 3.0, Stroke::new(2.0, t.accent), egui::StrokeKind::Inside);
                match object {
                    ProjectDropTarget::Rebind(_) => app.auto.add("script.rebindPreview", target.intersect(body), "Reconnect matching candles"),
                    ProjectDropTarget::Thumbnail { .. } => app.auto.add("script.addCandlePreview", target.intersect(body), "Add candle to this setup"),
                }
                ui.ctx().set_cursor_icon(egui::CursorIcon::Copy);
                if released && let Some(source) = crate::panels::dragged_project_item(ui) {
                    match object {
                        ProjectDropTarget::Rebind(take) => actions.push(Action::Rebind { take: *take, source: source.0 }),
                        ProjectDropTarget::Thumbnail { slate, start, end } => {
                            let (start, end) =
                                range.and_then(|(a, b)| doc.lines.get(a).zip(doc.lines.get(b))).map_or((*start, *end), |(a, b)| (a.id.0, b.id.0));
                            actions.push(Action::Command(
                                "script.addTake",
                                json!({"item": app.ui.script.item, "slate": slate, "source": source.0, "startLine": start, "endLine": end}),
                            ));
                        }
                    }
                    crate::panels::clear_drag(ui);
                }
            }
            let project_drop_range = project_drop_row.filter(|_| object_drop.is_none()).map(|index| range.unwrap_or((index, index)));
            if let Some((a, b)) = project_drop_range
                && let Some((&y0, &y1)) = tops.get(a).zip(tops.get(b + 1))
            {
                let preview = Rect::from_min_max(pos2(body.left(), base_y + y0), pos2(body.right(), base_y + y1)).intersect(body);
                if preview.is_positive() {
                    ui.painter().rect_filled(preview, 0.0, t.accent.gamma_multiply(0.18));
                    ui.painter().rect_stroke(preview, 0.0, Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
                    app.auto.add("script.dropPreview", preview, "Drop clip on these script lines");
                }
                ui.ctx().set_cursor_icon(egui::CursorIcon::Copy);
                if released && let Some(source) = crate::panels::dragged_project_item(ui) {
                    let x = pointer.map_or(0.0, |pointer| {
                        ((pointer.x - body.left() + app.ui.script.take_scroll) / body.width().max(1.0)).clamp(0.0, ScriptDocument::MAX_THUMBNAIL_X)
                    });
                    canvas_drop = Some((source, a, b, x));
                    // Selected rows anchor the new setup even when the pointer is over
                    // another row or a candle. Thumbnails own explicit setup drops.
                    if range.is_some() {
                        crate::panels::clear_drag(ui);
                    }
                }
            }
            let drag_hover_row =
                app.ui.script.drag_mark.and_then(|_| ui.input(|input| input.pointer.hover_pos())).filter(|pointer| body.contains(*pointer)).and_then(
                    |pointer| {
                        let row = first_visible(&tops, (pointer.y - base_y).max(0.0)).min(doc.lines.len().saturating_sub(1));
                        let (take_id, _) = app.ui.script.drag_mark?;
                        let take = doc.slates.iter().flat_map(|slate| &slate.takes).find(|take| take.id.0 == take_id)?;
                        let (&start, &end) = line_indices.get(&take.start_line.0).zip(line_indices.get(&take.end_line.0))?;
                        Some(row.clamp(start, end))
                    },
                );
            if app.ui.script.drag_mark.is_some() {
                if let Some(target) = drag_hover_row {
                    app.ui.script.drag_mark_target = Some(target);
                }
                ui.ctx().request_repaint();
            }
            for index in start..end {
                let (Some(&y0), Some(&y1)) = (tops.get(index), tops.get(index + 1)) else { continue };
                let row = Rect::from_min_max(pos2(body.left(), base_y + y0), pos2(body.right(), base_y + y1));
                if app.ui.script.show_row_colors.unwrap_or(true) && index % 2 == 1 {
                    let stripe = if t.field_bg.r() < 128 { Color32::from_white_alpha(4) } else { Color32::from_black_alpha(6) };
                    ui.painter().rect_filled(row.intersect(body), 0.0, stripe);
                }
                if range.is_some_and(|(a, b)| (a..=b).contains(&index)) {
                    ui.painter().rect_filled(row.intersect(body), 0.0, t.hover.gamma_multiply(0.7));
                }
                if drag_hover_row == Some(index) {
                    ui.painter().rect_filled(row.intersect(body), 0.0, t.hover.gamma_multiply(0.9));
                }
            }
            paint_take_connectors(
                app,
                ui,
                &slate_headers,
                ConnectorLayout { column_centers: &column_centers, line_indices: &line_indices, tops: &tops, base_y, body },
            );
            for index in start..end {
                let (Some(line), Some(&y0), Some(&y1)) = (doc.lines.get(index), tops.get(index), tops.get(index + 1)) else { continue };
                let row = Rect::from_min_size(pos2(ui.max_rect().left(), base_y + y0), vec2(body.width().max(1.0), y1 - y0));
                if row.intersects(body) {
                    row_view(
                        app,
                        ui,
                        row,
                        &margins,
                        index,
                        range.is_some_and(|(a, b)| (a..=b).contains(&index)),
                        line,
                        &columns,
                        &column_centers,
                        &line_indices,
                        &tops,
                        &mut clicked_mark,
                        &mut clicked_candle,
                        &mut foreground_click,
                        &mut take_click,
                        actions,
                    );
                }
            }
            // Avid's off-screen notation sits on top of the take line. Keep the
            // straight candle and its script marks beneath this narrow overlay.
            paint_offscreen_paths(app, ui, doc, &columns, &column_centers, &line_indices, &tops, base_y, body, start, end);
            // At their saved positions, candle endpoints retain drag priority over overlapping thumbnails.
            for header in slate_headers.iter().filter(|header| header.pin_offset == 0.0) {
                let thumbnail = thumbnail_rect(body.left(), base_y + tops[header.start_index], header, app.ui.script.take_scroll, thumb_w);
                if thumbnail.intersects(body) {
                    thumbnail_interaction(app, ui, header, thumbnail, body, &tops, base_y, doc, &mut foreground_click, &mut take_click, actions);
                }
            }
            for index in start..end {
                let (Some(&y0), Some(&y1)) = (tops.get(index), tops.get(index + 1)) else { continue };
                let row = Rect::from_min_size(pos2(ui.max_rect().left(), base_y + y0), vec2(body.width().max(1.0), y1 - y0));
                if !row.intersects(body) {
                    continue;
                }
                for (column, (slate, maybe_take, _)) in columns.iter().enumerate() {
                    let Some(take) = maybe_take else { continue };
                    if app.ui.script.drag_slate == Some(*slate) && app.ui.script.drag_slate_group {
                        continue;
                    }
                    let (Some(&take_start), Some(&take_end)) = (line_indices.get(&take.start_line.0), line_indices.get(&take.end_line.0)) else { continue };
                    if app.ui.script.screening.is_some_and(|pass| pass.records(take.id.0)) || (index != take_start && index != take_end) {
                        continue;
                    }
                    let cx = body.min.x + column_centers[column] - app.ui.script.take_scroll;
                    if cx + column_width * 0.5 < body.min.x || cx - column_width * 0.5 > body.max.x {
                        continue;
                    }
                    endpoint_interaction(
                        app,
                        ui,
                        take,
                        row,
                        body,
                        cx,
                        index,
                        take_start,
                        take_end,
                        &tops,
                        base_y,
                        doc,
                        &mut foreground_click,
                        &mut take_click,
                        actions,
                    );
                }
            }
            // A pinned header owns hits on the rows it temporarily covers.
            for header in &slate_headers {
                let thumbnail = thumbnail_rect(body.left(), base_y + tops[header.start_index], header, app.ui.script.take_scroll, thumb_w);
                if header.pin_offset > 0.0 && thumbnail.intersects(body) {
                    thumbnail_interaction(app, ui, header, thumbnail, body, &tops, base_y, doc, &mut foreground_click, &mut take_click, actions);
                }
                if thumbnail.intersects(body) {
                    thumbnail_paint(app, ui, header, thumbnail, body);
                }
                let number_activated = take_numbers(app, ui, header, &column_centers, thumbnail, body, actions);
                foreground_click |= number_activated;
                take_click |= number_activated;
            }
            if let Some(target) = app.ui.script.scroll_to_line
                && let Some(index) = doc.lines.iter().position(|line| line.id.0 == target)
                && let (Some(&y0), Some(&y1)) = (tops.get(index), tops.get(index + 1))
            {
                let target_rect = Rect::from_min_max(pos2(ui.max_rect().left(), base_y + y0), pos2(ui.max_rect().right(), base_y + y1));
                ui.scroll_to_rect(target_rect, Some(egui::Align::Center));
                app.ui.script.scroll_to_line = None;
            }
        });
    if let (Some(start), Some(end)) = (app.ui.script.lasso_start, app.ui.script.lasso_end) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        let lasso = Rect::from_two_pos(start, end).intersect(body);
        ui.painter().rect_filled(lasso, 0.0, t.accent.gamma_multiply(0.14));
        ui.painter().rect_stroke(lasso, 0.0, Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
        if released {
            foreground_click = true;
            let rows: Vec<_> = (0..doc.lines.len())
                .filter(|index| {
                    tops.get(*index).zip(tops.get(index + 1)).is_some_and(|(&a, &b)| {
                        Rect::from_min_max(pos2(body.left(), scroll_origin + a), pos2(body.right(), scroll_origin + b)).intersects(lasso)
                    })
                })
                .collect();
            if let (Some(&first), Some(&last)) = (rows.first(), rows.last()) {
                app.ui.script.selected_lines = Some((doc.lines[first].id.0, doc.lines[last].id.0));
                app.ui.script.selected_section_slates = slate_headers
                    .iter()
                    .filter(|header| {
                        let thumbnail = thumbnail_rect(body.min.x, scroll_origin + tops[header.start_index], header, app.ui.script.take_scroll, thumb_w);
                        thumbnail.intersects(lasso)
                            || doc.slates.iter().find(|slate| slate.id.0 == header.id).is_some_and(|slate| {
                                slate.takes.iter().enumerate().any(|(local, take)| {
                                    let Some((&a, &b)) = line_indices.get(&take.start_line.0).zip(line_indices.get(&take.end_line.0)) else { return false };
                                    let cx = body.left() + column_centers[header.first_column + local] - app.ui.script.take_scroll;
                                    let candle = Rect::from_min_max(
                                        pos2(cx - column_width * 0.5, scroll_origin + tops[a]),
                                        pos2(cx + column_width * 0.5, scroll_origin + tops[b + 1]),
                                    );
                                    candle.intersects(lasso)
                                })
                            })
                    })
                    .map(|header| header.id)
                    .collect();
            }
            app.ui.script.lasso_start = None;
            app.ui.script.lasso_end = None;
        }
    }
    if released {
        app.ui.script.drag_take_number = None;
    }
    if empty_canvas.clicked() && !foreground_click {
        app.ui.script.selected_lines = None;
    }
    if (empty_canvas.clicked() || foreground_click) && !take_click && !selecting_section {
        app.ui.script.clear_object_selection();
    }
    if let Some((take, mark, focus_source)) = clicked_mark {
        actions.push(Action::CueMark { take, mark, focus_source });
    } else if let Some((take, line)) = clicked_candle {
        actions.push(Action::CueLine { take, line });
    }
    if let Some((take, mark)) = app.ui.script.drag_mark
        && ui.input(|input| input.pointer.any_released())
    {
        if let Some(target) = app.ui.script.drag_mark_target
            && let Some(line) = doc.lines.get(target)
            && ui.input(|input| input.pointer.hover_pos().is_some_and(|pointer| body.contains(pointer)))
        {
            actions.push(Action::Command("script.moveMark", json!({"item": app.ui.script.item, "take": take, "mark": mark, "line": line.id.0})));
        }
        app.ui.script.drag_mark = None;
        app.ui.script.drag_mark_target = None;
    }
    if let Some((source, start, end, x)) = canvas_drop
        && (range.is_some() || crate::panels::dragged_project_item(ui) == Some(source))
    {
        if let (Some(a), Some(b)) = (doc.lines.get(start), doc.lines.get(end)) {
            // Without a row selection, explicit thumbnail and candle targets may
            // consume the payload first. Otherwise commit the exact preview range.
            actions.push(Action::Command(
                "script.addTake",
                json!({"item": app.ui.script.item, "source": source.0, "startLine": a.id.0, "endLine": b.id.0, "x": x}),
            ));
        }
        crate::panels::clear_drag(ui);
    }
}

/// Explicit thumbnail targets and missing sources precede row-range setup creation.
/// Topmost thumbnails own their rectangle, including when they overlap a candle.
#[allow(clippy::too_many_arguments)]
fn project_object_drop_target(
    app: &FilmcraftApp,
    pointer: egui::Pos2,
    body: Rect,
    base_y: f32,
    headers: &[SlateHeader<'_>],
    columns: &[(u64, Option<&ScriptTake>, Color32)],
    centers: &[f32],
    indices: &HashMap<u64, usize>,
    tops: &[f32],
    thumb_w: f32,
) -> Option<(ProjectDropTarget, Rect)> {
    for header in headers.iter().rev() {
        let Some(&row_y) = tops.get(header.start_index) else { continue };
        let rect = thumbnail_rect(body.left(), base_y + row_y, header, app.ui.script.take_scroll, thumb_w);
        if rect.contains(pointer) {
            let target = if recovery::needs_rebind(app, header.display_take) {
                ProjectDropTarget::Rebind(header.display_take.id.0)
            } else {
                ProjectDropTarget::Thumbnail { slate: header.id, start: header.last_take.start_line.0, end: header.last_take.end_line.0 }
            };
            return Some((target, rect));
        }
    }
    let column_width = app.ui.script.take_column_width();
    for (column, (_, take, _)) in columns.iter().enumerate().rev() {
        let Some(take) = take else { continue };
        let Some((start, end)) = coverage_rows(&app.ui.script, take, indices) else { continue };
        let Some((&top, &bottom)) = tops.get(start).zip(tops.get(end.saturating_add(1))) else { continue };
        let Some(&center) = centers.get(column) else { continue };
        let x = body.left() + center - app.ui.script.take_scroll;
        let rect = Rect::from_min_max(pos2(x - column_width * 0.5, base_y + top), pos2(x + column_width * 0.5, base_y + bottom));
        if rect.contains(pointer) {
            return recovery::needs_rebind(app, take).then_some((ProjectDropTarget::Rebind(take.id.0), rect));
        }
    }
    None
}

fn take_scrollbar(app: &mut FilmcraftApp, ui: &mut egui::Ui, bar: Rect, visible: f32, left: f32, scroll_span: f32) {
    let total = visible + scroll_span;
    // Match the Timeline's rounded track and thumb, with standard egui scrolling
    // and no zoom handles. Only take columns move; script text stays fixed.
    let mut scroll_ui = ui.new_child(egui::UiBuilder::new().max_rect(bar));
    scroll_ui.set_clip_rect(bar);
    let style = egui::style::ScrollStyle { bar_width: 9.0, handle_min_length: 34.0, ..egui::style::ScrollStyle::solid() };
    scroll_ui.spacing_mut().scroll = style;
    let t = app.tokens;
    let visuals = scroll_ui.visuals_mut();
    visuals.extreme_bg_color = t.separator;
    for (widget, fill) in [
        (&mut visuals.widgets.inactive, t.scroll_thumb),
        (&mut visuals.widgets.hovered, t.scroll_thumb_hover),
        (&mut visuals.widgets.active, t.scroll_thumb_hover),
    ] {
        widget.bg_fill = fill;
        widget.corner_radius = egui::CornerRadius::same(5);
    }
    let output = egui::ScrollArea::horizontal()
        .id_salt("script.takeScroll")
        .auto_shrink([false, false])
        .min_scrolled_height(0.0)
        .max_height(bar.height())
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .scroll_source(egui::scroll_area::ScrollSource::SCROLL_BAR)
        .horizontal_scroll_offset(app.ui.script.take_scroll - left)
        .animated(false)
        .show(&mut scroll_ui, |ui| {
            ui.allocate_space(vec2(total, 1.0));
        });
    let offset = output.state.clamped_offset().x.clamp(0.0, scroll_span);
    app.ui.script.take_scroll = left + offset;
    let track = Rect::from_min_max(pos2(bar.left(), output.inner_rect.bottom() + style.bar_inner_margin), bar.max);
    let width = (track.width() * visible / total.max(1.0)).max(style.handle_min_length).min(track.width());
    let thumb = Rect::from_min_size(pos2(track.left() + (track.width() - width) * offset / scroll_span, track.top()), vec2(width, track.height()));
    app.auto.add("script.takeScroll", track, "Scroll take columns");
    app.auto.add("script.takeScroll.thumb", thumb, "Visible take columns");
}

fn margin_ruler(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, margins: &super::layout::Margins) {
    let t = app.tokens;
    let paint = ui.painter();
    paint.line_segment([pos2(rect.left(), rect.bottom() - 1.0), pos2(rect.right(), rect.bottom() - 1.0)], Stroke::new(1.0, t.separator.gamma_multiply(0.55)));
    for tick in 0..=((rect.width() / 20.0).ceil() as usize) {
        let x = rect.left() + tick as f32 * 20.0;
        if x > rect.right() {
            break;
        }
        let length = if tick % 4 == 0 { 7.0 } else { 3.0 };
        paint.line_segment([pos2(x, rect.bottom() - 2.0), pos2(x, rect.bottom() - length - 2.0)], Stroke::new(1.0, t.text_dim.gamma_multiply(0.45)));
    }
    for (id, x, description, left_marker) in [
        ("script.margin.left", rect.left() + margins.left, tl!("Drag to change the script's left margin"), true),
        ("script.margin.right", rect.left() + margins.right, tl!("Drag to change script wrapping"), false),
    ] {
        let marker = Rect::from_center_size(pos2(x, rect.center().y), vec2(16.0, rect.height()));
        let response = ui.interact(marker, egui::Id::unique(id), Sense::drag()).on_hover_cursor(egui::CursorIcon::ResizeHorizontal).on_hover_text(description);
        app.auto.add(id, response.rect, description);
        paint.add(egui::Shape::convex_polygon(
            vec![pos2(x - 4.0, rect.top() + 2.0), pos2(x + 4.0, rect.top() + 2.0), pos2(x, rect.top() + 9.0)],
            t.text_dim.gamma_multiply(0.85),
            Stroke::NONE,
        ));
        if response.dragged() {
            if left_marker {
                app.ui.script.text_inset = Some(margins.left_range.clamp(margins.left + response.drag_delta().x));
            } else {
                app.ui.script.text_column_width = Some(margins.right_range.clamp(margins.right + response.drag_delta().x));
            }
            ui.ctx().request_repaint();
        }
    }
}

fn outline_color(app: &FilmcraftApp, color: ScriptColor) -> Color32 {
    if color == ScriptColor::Default {
        return app.tokens.text_dim;
    }
    let swatch = craft_theme::Rgba(script_color(app, color).to_array());
    let background = craft_theme::Rgba(app.tokens.panel_bg.to_array());
    let [r, g, b, _] = craft_theme::ensure_contrast(swatch, background, 3.0).0;
    Color32::from_rgb(r, g, b)
}

fn thumbnail_rect(right_x: f32, row_y: f32, header: &SlateHeader<'_>, scroll: f32, width: f32) -> Rect {
    let group_center = right_x + header.center_x - scroll;
    let height = thumbnail_height(width);
    Rect::from_min_size(pos2(group_center - width * 0.5, row_y + header.pin_offset - TAKE_HEADER_H - height), vec2(width, height))
}

/// Paint one narrow overlay for each contiguous off-screen passage. Restarting on every
/// script row leaves visible seams at the zigzag joins.
#[allow(clippy::too_many_arguments)]
fn paint_offscreen_paths(
    app: &FilmcraftApp,
    ui: &egui::Ui,
    doc: &ScriptDocument,
    columns: &[(u64, Option<&ScriptTake>, Color32)],
    column_centers: &[f32],
    line_indices: &HashMap<u64, usize>,
    tops: &[f32],
    base_y: f32,
    clip: Rect,
    visible_start: usize,
    visible_end: usize,
) {
    let paint = ui.painter().with_clip_rect(clip);
    let column_width = app.ui.script.take_column_width();
    let candle_width = app.ui.script.candle_stroke_width();
    let zigzag = candle_width * 0.5 + 2.5;
    let core_width = egui::remap_clamp(candle_width, super::MIN_CANDLE_W..=super::DEFAULT_CANDLE_W, 1.0..=1.25);
    let core = Stroke::new(core_width, Color32::BLACK);
    let outline = Stroke::new(core_width * 2.0, Color32::LIGHT_GRAY);
    for (column, (slate, maybe_take, _)) in columns.iter().enumerate() {
        let Some(take) = maybe_take else { continue };
        let Some((start, end)) = coverage_rows(&app.ui.script, take, line_indices) else { continue };
        let cx = clip.left() + column_centers[column] - app.ui.script.take_scroll;
        if cx + column_width * 0.5 < clip.left() || cx - column_width * 0.5 > clip.right() {
            continue;
        }
        let mut overlay = Vec::new();
        let flush = |overlay: &mut Vec<egui::Pos2>| {
            if overlay.len() > 1 {
                // Two strokes on the same path keep a thin, continuous edge through each bend.
                let path = std::mem::take(overlay);
                paint.add(egui::Shape::line(path.clone(), outline));
                paint.add(egui::Shape::line(path, core));
            }
        };
        let preview_y = if app.ui.script.drag_slate == Some(*slate) && app.ui.script.drag_slate_group { app.ui.script.drag_slate_delta.y } else { 0.0 };
        for index in start.max(visible_start.saturating_sub(1))..=end.min(visible_end) {
            let Some(line) = doc.lines.get(index) else { continue };
            if !take.offscreen_lines.contains(&line.id) {
                flush(&mut overlay);
                continue;
            }
            let row = Rect::from_min_max(pos2(cx, base_y + tops[index] + preview_y), pos2(cx, base_y + tops[index + 1] + preview_y));
            let (y0, y1) = candle_row_bounds(row);
            let delta = (y1 - y0).max(0.0);
            let points = [pos2(cx, y0), pos2(cx - zigzag, y0 + delta / 3.0), pos2(cx + zigzag, y0 + delta * 2.0 / 3.0), pos2(cx, y1)];
            overlay.extend(points.iter().copied().skip(usize::from(!overlay.is_empty())));
        }
        flush(&mut overlay);
    }
}

#[allow(clippy::too_many_arguments)]
fn row_view(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    row: Rect,
    margins: &super::layout::Margins,
    index: usize,
    selected: bool,
    line: &ScriptLine,
    columns: &[(u64, Option<&ScriptTake>, Color32)],
    column_centers: &[f32],
    line_indices: &HashMap<u64, usize>,
    tops: &[f32],
    clicked_mark: &mut Option<(u64, u64, bool)>,
    clicked_candle: &mut Option<(u64, u64)>,
    foreground_click: &mut bool,
    take_click: &mut bool,
    actions: &mut Vec<Action>,
) {
    let t = app.tokens;
    let (text_inset, left_w) = (margins.left, margins.right);
    let left = Rect::from_min_size(row.min, vec2(left_w, row.height()));
    let right = row;
    let interaction = ui.interact(row, egui::Id::unique(("script.line", line.id.0)), Sense::click());
    interaction.widget_info(|| {
        let name = if line.text.trim().is_empty() { tlf!("Blank line {number}", number = index + 1) } else { line.text.clone() };
        egui::WidgetInfo::selected(egui::Role::ListBoxOption, true, selected, name)
    });
    app.auto.add_response(&format!("script.line.{}", line.id.0), &interaction, &line.text);
    // Select on press: a slight pointer slip or releasing Shift before the
    // mouse button must not leave the range at the previous row.
    let select_pressed =
        interaction.contains_pointer() && interaction.is_pointer_button_down_on() && ui.input(|input| input.pointer.primary_pressed() && !input.modifiers.alt);
    let select_activated = interaction.clicked() && !interaction.clicked_by(egui::PointerButton::Primary);
    if select_pressed || select_activated {
        select_line(&mut app.ui.script, line, shift_click(ui));
    }
    *foreground_click |= select_pressed || interaction.clicked();
    if app.ui.script.edit_mode {
        let mut edit = interaction.has_focus() && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F2));
        interaction.clone().context_menu(|ui| {
            if ui.button(tl!("Edit Line")).clicked() {
                edit = true;
                ui.close();
            }
            if ui.button(tl!("Insert Line Below")).clicked() {
                actions.push(Action::Command("script.insertLine", json!({"item": app.ui.script.item, "after": line.id.0, "text": ""})));
                ui.close();
            }
            if ui.button(tl!("Delete Line")).clicked() {
                actions.push(Action::Command("script.deleteLine", json!({"item": app.ui.script.item, "line": line.id.0})));
                ui.close();
            }
        });
        if edit && super::finish_script_fields(app) {
            select_line(&mut app.ui.script, line, false);
            app.ui.script.edit_line = Some(line.id.0);
            app.ui.script.edit_text = line.text.clone();
            app.ui.script.edit_caret = Some(line.text.chars().count());
        }
    }
    let (offset, width) = super::layout::row_column(line.element, text_inset, left_w, app.ui.script.layout_space_width);
    let galley = super::layout::row_galley(ui, line, super::layout::script_font(&app.ui.script), t.text, width);
    let padding = f32::from(app.ui.script.row_spacing()) * 0.5;
    let text_rect = Rect::from_min_size(pos2(left.min.x + offset, left.min.y + padding), vec2(width, left.height() - 2.0 * padding));
    let origin = super::layout::row_alignment(line.element).pos_in_rect(&text_rect);
    let text_area = Rect::from_min_max(pos2(left.left() + text_inset, row.top()), left.max);
    if app.ui.script.edit_mode
        && interaction.hovered()
        && ui.input(|input| input.modifiers.is_none())
        && let Some(pointer) = ui.ctx().pointer_hover_pos().filter(|pos| text_area.contains(*pos))
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
        if interaction.clicked_by(egui::PointerButton::Primary) && app.ui.script.edit_line != Some(line.id.0) {
            app.ui.script.edit_line = Some(line.id.0);
            app.ui.script.edit_text = line.text.clone();
            app.ui.script.edit_caret = Some(galley.cursor_from_pos(pointer - origin).index.into());
        }
    }
    if app.ui.script.edit_mode && app.ui.script.edit_line == Some(line.id.0) {
        row_text_editor(app, ui, line, index, text_rect, actions);
    } else {
        let clipped = galley.size().y > text_rect.height();
        ui.painter().with_clip_rect(text_rect).galley(origin, galley, t.text);
        if clipped {
            interaction.on_hover_text(&line.text);
        }
    }
    // Paint the margin editor over any script text it temporarily covers.
    row_labels(app, ui, line, RowLabelLayout { left, text_inset, scene_start: margins.scene_start, index }, foreground_click);
    let clip = Rect::from_min_max(right.min, row.max);
    let column_width = app.ui.script.take_column_width();
    let fill_width = app.ui.script.candle_stroke_width();
    for (column, (slate, maybe_take, outline)) in columns.iter().enumerate() {
        let Some(take) = maybe_take else { continue };
        let cx = right.min.x + column_centers[column] - app.ui.script.take_scroll;
        if cx + column_width * 0.5 < right.min.x || cx - column_width * 0.5 > right.max.x {
            continue;
        }
        let Some((start, end)) = coverage_rows(&app.ui.script, take, line_indices) else { continue };
        if !(start..=end).contains(&index) {
            continue;
        }
        let preview_y = if app.ui.script.drag_slate == Some(*slate) && app.ui.script.drag_slate_group { app.ui.script.drag_slate_delta.y } else { 0.0 };
        let draw_row = row.translate(vec2(0.0, preview_y));
        let draw_clip = clip.translate(vec2(0.0, preview_y)).intersect(ui.clip_rect());
        let row_color = take.line_colors.iter().find(|entry| entry.line == line.id).map_or(take.color, |entry| entry.color);
        let color = script_color(app, row_color);
        let selected_take = app.ui.script.selected_take == Some(take.id.0);
        let stroke = Stroke::new(fill_width, color);
        // Strokes are centered on the same path: selection adds a thicker
        // outline equally on both sides of the colored candle.
        let halo = Stroke::new(fill_width + if selected_take { 4.0 } else { 2.0 }, *outline);
        let paint = ui.painter().with_clip_rect(draw_clip);
        let (candle_top, candle_bottom) = candle_row_bounds(draw_row);
        paint.line_segment([pos2(cx, candle_top), pos2(cx, candle_bottom)], halo);
        paint.line_segment([pos2(cx, candle_top), pos2(cx, candle_bottom)], stroke);
        // Keep short equal caps in the outline color at the coverage boundaries.
        let segment_height = (candle_bottom - candle_top).max(0.0);
        let cap_height = if start == end {
            CANDLE_CAP_H.min(segment_height * 0.5)
        } else {
            let first_span = tops.get(start).zip(tops.get(start + 1)).map_or(0.0, |(&top, &bottom)| (bottom - top).max(0.0));
            let last_span = tops.get(end).zip(tops.get(end + 1)).map_or(0.0, |(&top, &bottom)| (bottom - top).max(0.0));
            CANDLE_CAP_H.min(first_span).min(last_span)
        };
        if index == start {
            paint.rect_filled(Rect::from_min_size(pos2(cx - halo.width * 0.5, candle_top), vec2(halo.width, cap_height)), 0.0, *outline);
        }
        if index == end {
            paint.rect_filled(Rect::from_min_size(pos2(cx - halo.width * 0.5, candle_bottom - cap_height), vec2(halo.width, cap_height)), 0.0, *outline);
        }
        let candle = Rect::from_min_size(pos2(cx - column_width * 0.5, draw_row.min.y), vec2(column_width, draw_row.height()));
        let response = ui.interact(candle.intersect(draw_clip), egui::Id::unique(("script.candle", take.id.0, line.id.0)), Sense::click());
        app.auto.add(&format!("script.take.{}.line.{}", take.id.0, line.id.0), response.rect, "Take coverage");
        preview_focus(app, ui, &response, *slate, take.id.0);
        let recording = app.ui.script.screening.is_some_and(|pass| pass.records(take.id.0));
        if recording {
            let name = tlf!("Record script mark on row {row}", row = index + 1);
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
            response.clone().on_hover_text(name);
        }
        if response.clicked() {
            response.request_focus();
            *foreground_click = true;
            *take_click = true;
            let extend = !recording
                && shift_click(ui)
                && app.ui.script.selected_take == Some(take.id.0)
                && app.ui.script.selected_lines.is_some_and(|(anchor, _)| line_indices.get(&anchor).is_some_and(|at| (start..=end).contains(at)));
            let anchor = if extend { app.ui.script.selected_lines.map_or(line.id.0, |pair| pair.0) } else { line.id.0 };
            app.ui.script.selected_slate = Some(*slate);
            app.ui.script.selected_thumbnail = None;
            app.ui.script.selected_take = Some(take.id.0);
            app.ui.script.selected_lines = Some((anchor, line.id.0));
            app.ui.script.selected_mark = None;
            if recording {
                actions.push(Action::AddMarkAtSelection);
            }
        }
        if !recording && response.double_clicked() && !shift_click(ui) {
            response.surrender_focus();
            *clicked_candle = Some((take.id.0, line.id.0));
        }
        response.clone().context_menu(|ui| take_menu(app, ui, take, actions));
        if response.contains_pointer()
            && ui.input(|input| input.pointer.any_released())
            && let Some(source) = crate::panels::dragged_project_item(ui)
        {
            actions.push(Action::Rebind { take: take.id.0, source: source.0 });
            crate::panels::clear_drag(ui);
        }
        // Draw the dragged mark on top of an existing mark at the destination row.
        // Otherwise the preview can disappear until the pointer is released.
        let dragged_here = take.marks.iter().find(|mark| {
            app.ui.script.drag_mark == Some((take.id.0, mark.id.0))
                && line_indices.get(&mark.line.0).is_some_and(|row| (start..=end).contains(row))
                && app.ui.script.drag_mark_target == Some(index)
        });
        let mark = dragged_here.or_else(|| take.marks.iter().find(|mark| app.ui.script.drag_mark != Some((take.id.0, mark.id.0)) && mark.line == line.id));
        if let Some(mark) = mark {
            let mark_y = draw_row.center().y;
            let gap = app.ui.script.script_mark_gap();
            let radius = app.ui.script.script_mark_radius().min(draw_row.height() * 0.5);
            let hit_size = vec2(gap + 2.0 * radius + 2.0, (2.0 * radius).max(18.0).min(draw_row.height()));
            let mark_rect = Rect::from_center_size(pos2(cx, mark_y), hit_size);
            crate::icons::paint_script_mark(&paint, mark_rect.center(), radius, gap, t.text_dim);
            // During a recording pass the entire row, including the painted mark, accepts one timing click.
            if recording {
                continue;
            }
            let response = ui
                .interact(mark_rect.intersect(draw_clip), egui::Id::unique(("script.mark", mark.id.0)), Sense::click_and_drag())
                .on_hover_text(tl!("Click to cue Source; Command/Ctrl-drag to move this mark to another script line"));
            app.auto.add(&format!("script.mark.{}", mark.id.0), response.rect, "Open this mark in Source monitor");
            if response.drag_started() && ui.input(|input| input.modifiers.command) {
                app.ui.script.drag_mark = Some((take.id.0, mark.id.0));
                app.ui.script.drag_mark_target = Some(index);
            }
            *take_click |= response.clicked();
            if response.clicked() && shift_click(ui) {
                *foreground_click = true;
                let extend = app.ui.script.selected_take == Some(take.id.0);
                app.ui.script.selected_slate = Some(*slate);
                app.ui.script.selected_thumbnail = None;
                app.ui.script.selected_take = Some(take.id.0);
                select_line(&mut app.ui.script, line, extend);
            } else if response.clicked() && !ui.input(|input| input.modifiers.command) {
                *foreground_click = true;
                app.ui.script.selected_slate = Some(*slate);
                app.ui.script.selected_thumbnail = None;
                app.ui.script.selected_take = Some(take.id.0);
                select_line(&mut app.ui.script, line, false);
                app.ui.script.selected_mark = Some(mark.id.0);
                *clicked_mark = Some((take.id.0, mark.id.0, response.double_clicked()));
            }
            response.context_menu(|ui| {
                if ui.button(tl!("Delete Mark")).clicked() {
                    actions.push(Action::Command("script.deleteMark", json!({"item": app.ui.script.item, "take": take.id.0, "mark": mark.id.0})));
                    ui.close();
                }
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn endpoint_interaction(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    take: &ScriptTake,
    row: Rect,
    clip: Rect,
    cx: f32,
    index: usize,
    start: usize,
    end: usize,
    tops: &[f32],
    base_y: f32,
    doc: &ScriptDocument,
    foreground_click: &mut bool,
    take_click: &mut bool,
    actions: &mut Vec<Action>,
) {
    let (candle_top, candle_bottom) = candle_row_bounds(row);
    for (top, y) in [(true, candle_top), (false, candle_bottom)] {
        if (top && index != start) || (!top && index != end) {
            continue;
        }
        let handle = Rect::from_center_size(pos2(cx, y), vec2(app.ui.script.take_column_width().min(24.0), 14.0)).intersect(clip);
        let response = ui
            .interact(handle, egui::Id::unique(("script.endpoint", take.id.0, top)), Sense::click_and_drag())
            .on_hover_cursor(egui::CursorIcon::ResizeVertical)
            .on_hover_text(tl!("Command-drag (Mac) or Ctrl-drag (Windows) to adjust candle length"));
        app.auto.add(&format!("script.take.{}.{}Handle", take.id.0, if top { "top" } else { "bottom" }), response.rect, "Adjust candle length");
        if response.clicked() || response.drag_started() {
            *foreground_click = true;
            *take_click = true;
        }
        if response.clicked() {
            let line = if top { take.start_line } else { take.end_line };
            let extend = shift_click(ui) && app.ui.script.selected_take == Some(take.id.0);
            let anchor = if extend { app.ui.script.selected_lines.map_or(line.0, |pair| pair.0) } else { line.0 };
            app.ui.script.selected_slate = doc.slates.iter().find(|slate| slate.takes.iter().any(|candidate| candidate.id == take.id)).map(|slate| slate.id.0);
            app.ui.script.selected_thumbnail = None;
            app.ui.script.selected_take = Some(take.id.0);
            app.ui.script.selected_lines = Some((anchor, line.0));
            app.ui.script.selected_mark = None;
        }
        if response.drag_started() && ui.input(|input| input.modifiers.command) {
            app.ui.script.drag_endpoint = Some((take.id.0, top));
            app.ui.script.drag_target = Some(index);
        }
        if app.ui.script.drag_endpoint == Some((take.id.0, top)) {
            if let Some(pointer) = response.interact_pointer_pos() {
                let target = first_visible(tops, (pointer.y - base_y).max(0.0)).min(doc.lines.len().saturating_sub(1));
                app.ui.script.drag_target = Some(if top { target.min(end) } else { target.max(start) });
            }
            if response.drag_stopped() {
                if let Some(target) = app.ui.script.drag_target.and_then(|index| doc.lines.get(index)) {
                    actions.push(Action::Command(
                        "script.setCoverage",
                        json!({"item": app.ui.script.item, "take": take.id.0,
                        "startLine": if top { target.id.0 } else { take.start_line.0 },
                        "endLine": if top { take.end_line.0 } else { target.id.0 }}),
                    ));
                }
                app.ui.script.drag_endpoint = None;
                app.ui.script.drag_target = None;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn thumbnail_interaction(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    header: &SlateHeader<'_>,
    thumbnail: Rect,
    clip: Rect,
    tops: &[f32],
    base_y: f32,
    doc: &ScriptDocument,
    foreground_click: &mut bool,
    take_click: &mut bool,
    actions: &mut Vec<Action>,
) {
    let response = ui.interact(thumbnail.intersect(clip), egui::Id::unique(("script.thumbnail", header.id)), Sense::click_and_drag());
    if response.hovered() || response.is_pointer_button_down_on() || response.dragged() {
        let move_setup = if app.ui.script.drag_slate == Some(header.id) { app.ui.script.drag_slate_group } else { ui.input(|i| i.modifiers.command) };
        ui.ctx().set_cursor_icon(if move_setup { egui::CursorIcon::Move } else { egui::CursorIcon::Grab });
    }
    let label = tlf!("Setup thumbnail: {name}", name = header.slate.name);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, response.enabled(), &label));
    app.auto.add_response(&format!("script.slate.{}.thumbnail", header.id), &response, &label);
    if response.clicked() || response.drag_started() {
        *foreground_click = true;
        *take_click = true;
    }
    if response.drag_started() && app.ui.script.lasso_start.is_none() {
        app.ui.script.drag_slate = Some(header.id);
        app.ui.script.drag_slate_target = Some(header.start_index);
        app.ui.script.drag_slate_group = ui.input(|input| input.modifiers.command);
        app.ui.script.drag_slate_delta = egui::Vec2::ZERO;
        app.ui.script.drag_slate_origin_x = thumbnail.center().x;
        app.ui.script.drag_slate_grab_y = response.interact_pointer_pos().map_or(-thumbnail.height() * 0.5, |pointer| pointer.y - thumbnail.bottom());
    }
    if response.dragged() && app.ui.script.drag_slate == Some(header.id) {
        app.ui.script.drag_slate_delta.x += response.drag_delta().x;
    }
    if app.ui.script.drag_slate == Some(header.id) {
        if let Some(pointer) = response.interact_pointer_pos() {
            let bottom_y = (pointer.y - app.ui.script.drag_slate_grab_y + TAKE_HEADER_H - header.pin_offset - base_y).max(0.0);
            let lower = first_visible(tops, bottom_y).min(doc.lines.len().saturating_sub(1));
            let upper = (lower + 1).min(doc.lines.len().saturating_sub(1));
            let mut target = if (tops[upper] - bottom_y).abs() < (tops[lower] - bottom_y).abs() { upper } else { lower };
            if app.ui.script.drag_slate_group
                && let Some(slate) = doc.slates.iter().find(|slate| slate.id.0 == header.id)
            {
                // A whole setup cannot move past either script edge. Stop at the nearest
                // valid row instead of previewing a move that the document will reject.
                let bounds = slate
                    .takes
                    .iter()
                    .flat_map(|take| [take.start_line, take.end_line])
                    .filter_map(|line| doc.line_index(line))
                    .fold((header.start_index, header.start_index), |(lo, hi), at| (lo.min(at), hi.max(at)));
                let offset = target as i64 - header.start_index as i64;
                let offset = offset.clamp(-(bounds.0 as i64), doc.lines.len() as i64 - 1 - bounds.1 as i64);
                target = (header.start_index as i64 + offset) as usize;
            }
            app.ui.script.drag_slate_target = Some(target);
            app.ui.script.drag_slate_delta.y = tops[target] - tops[header.start_index];
        }
        if response.drag_stopped() {
            if let Some(target) = app.ui.script.drag_slate_target {
                let x = ((app.ui.script.drag_slate_origin_x + app.ui.script.drag_slate_delta.x - clip.left() + app.ui.script.take_scroll)
                    / clip.width().max(1.0))
                .clamp(0.0, ScriptDocument::MAX_THUMBNAIL_X);
                if app.ui.script.drag_slate_group {
                    let delta = target as i64 - header.start_index as i64;
                    actions.push(Action::Command("script.shiftSlate", json!({"item": app.ui.script.item, "slate": header.id, "delta": delta, "x": x})));
                } else if let Some(line) = doc.lines.get(target) {
                    actions.push(Action::Command("script.moveThumbnail", json!({"item": app.ui.script.item, "slate": header.id, "line": line.id.0, "x": x})));
                }
            }
            // Keep painting the release-frame preview until the queued command commits.
            // Clearing it here briefly paints the old stored position before the edit runs.
            actions.push(Action::FinishSlateDrag);
        }
    }
    if response.clicked() {
        app.ui.script.selected_slate = Some(header.id);
        response.request_focus();
        app.ui.script.selected_thumbnail = Some(header.id);
        app.ui.script.selected_mark = None;
        if let Some(slate) = doc.slates.iter().find(|slate| slate.id.0 == header.id)
            && !slate.takes.iter().any(|take| app.ui.script.selected_take == Some(take.id.0))
        {
            app.ui.script.selected_take = slate.takes.first().map(|take| take.id.0);
        }
        app.ui.script.thumbnail_shuttle_count = 0;
    }
    preview_focus(app, ui, &response, header.id, header.display_take.id.0);
    if response.double_clicked() && !shift_click(ui) {
        if let Some(source) = header.source {
            response.surrender_focus();
            actions.push(Action::CueThumbnail { source, time: header.source_time });
        } else {
            app.ui.status = tl!("Reattach this candle's source first.").into();
        }
    }
    header_menu(ui, &response).show(|ui| {
        let title = tl!("Tree Outline Color");
        let palette = ui.menu_button(title, |ui| {
            for color in ScriptColor::ALL {
                let label = if color == ScriptColor::Default { tl!("Theme Default") } else { crate::i18n::t(color.name()) };
                let choice = ui.selectable_label(header.slate.outline_color == color, label);
                app.auto.add_response(&format!("script.slate.{}.outline.{}", header.id, color.name()), &choice, label);
                if choice.clicked() {
                    actions.push(Action::Command("script.setTreeOutlineColor", json!({"item":app.ui.script.item, "slate":header.id, "color":color.name()})));
                    ui.close();
                }
            }
        });
        app.auto.add_response(&format!("script.slate.{}.outline", header.id), &palette.response, title);
        recovery::source_menu(app, ui, header.display_take, actions);
        if let Some(source) = header.last_take.source
            && ui.button(tl!("Add Another Candle")).clicked()
        {
            actions.push(Action::Command(
                "script.addTake",
                json!({"item": app.ui.script.item, "slate": header.id,
                    "source": source.0, "startLine": header.last_take.start_line.0, "endLine": header.last_take.end_line.0}),
            ));
            ui.close();
        }
    });
}

fn header_menu(ui: &egui::Ui, response: &egui::Response) -> egui::Popup<'static> {
    let popup = egui::Popup::context_menu(response);
    if response.has_focus() && ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::F10)) {
        popup.at_position(response.rect.left_bottom()).open_memory(egui::SetOpenCommand::Bool(true))
    } else if popup.is_open() && egui::Popup::position_of_id(ui.ctx(), popup.get_id()).is_none() {
        // A keyboard-opened menu has no saved pointer position on subsequent frames.
        popup.at_position(response.rect.left_bottom())
    } else {
        popup
    }
}

fn thumbnail_paint(app: &mut FilmcraftApp, ui: &egui::Ui, header: &SlateHeader<'_>, thumbnail: Rect, clip: Rect) {
    let t = app.tokens;
    let shown = if app.ui.script.drag_slate == Some(header.id) { thumbnail.translate(vec2(0.0, app.ui.script.drag_slate_delta.y)) } else { thumbnail };
    let picture = Rect::from_min_size(shown.min, vec2(shown.width(), shown.width() * 9.0 / 16.0));
    let chin = Rect::from_min_max(pos2(shown.left(), picture.bottom()), shown.max);
    let paint = ui.painter().with_clip_rect(clip);
    paint.rect_filled(shown, 3.0, t.field_bg);
    let selected = app.ui.script.selected_slate == Some(header.id) || app.ui.script.selected_section_slates.contains(&header.id);
    paint.rect_filled(chin, 1.0, if selected { t.hover } else { t.field_bg });
    if let Some(source) = header.source
        && let Some(examples) = super::practice::examples(app, source)
    {
        if let Some((texture, size)) = app.thumbnail_in(ui.ctx(), examples, source, header.source_time.unwrap_or(Tick::ZERO), shown.width().round() as u32, 0) {
            paint.image(texture, crate::panels::monitor::fit(picture, size.x, size.y), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
    } else if let Some(source) = header.source.and_then(|id| app.session.project.item(id)) {
        let resolved = app.session.project.resolve_media(source.id);
        let thumb_item = resolved.map_or(source.id, |value| value.0);
        let thumb_time = header.source_time.unwrap_or_else(|| resolved.and_then(|(_, _, span)| span.map(|range| range.start)).unwrap_or(Tick::ZERO));
        if let Some((texture, size)) = app.thumbnail(ui.ctx(), thumb_item, thumb_time, shown.width().round() as u32) {
            paint.image(texture, crate::panels::monitor::fit(picture, size.x, size.y), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
    }
    paint.with_clip_rect(chin.shrink2(vec2(4.0, 0.0))).text(
        pos2(chin.left() + 5.0, chin.center().y),
        Align2::LEFT_CENTER,
        header.source_name,
        Tokens::ui(10.0),
        t.text,
    );
    paint.rect_stroke(shown, 3.0, Stroke::new(if selected { 1.75 } else { 1.25 }, header.outline), egui::StrokeKind::Middle);
}

fn preview_focus(app: &mut FilmcraftApp, ui: &egui::Ui, response: &egui::Response, slate: u64, take: u64) {
    if response.has_focus() {
        ui.memory_mut(|m| m.set_focus_lock_filter(response.id, egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
        app.ui.script.preview_focus = Some((response.id, slate, take));
    }
}

/// Each candle's take number hangs from the shared setup thumbnail, even when the
/// thumbnail floats above or below the candle's first script line.
fn take_numbers(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    header: &SlateHeader<'_>,
    centers: &[f32],
    thumbnail: Rect,
    clip: Rect,
    actions: &mut Vec<Action>,
) -> bool {
    let slate = header.slate;
    let preview_y = if app.ui.script.drag_slate == Some(header.id) { app.ui.script.drag_slate_delta.y } else { 0.0 };
    let bottom = thumbnail.bottom() + preview_y;
    let paint = ui.painter().with_clip_rect(clip);
    if bottom + TAKE_NUMBER_H < clip.top() || bottom > clip.bottom() {
        return false;
    }
    let mut activated = false;
    let origin_x = clip.left() - app.ui.script.take_scroll;
    let centers = &centers[header.first_column..header.first_column + header.take_boxes.len()];
    for (ordinal, ((take, take_box), center)) in slate.takes.iter().zip(&header.take_boxes).zip(centers).enumerate() {
        let cx = origin_x + center;
        let meta = Rect::from_min_size(pos2(cx - take_box.width * 0.5, bottom), vec2(take_box.width, TAKE_NUMBER_H));
        let hit = meta.intersect(clip);
        if !hit.is_positive() {
            continue;
        }
        let response = ui.interact(hit, egui::Id::unique(("script.take.number", take.id.0)), Sense::click_and_drag());
        let selected = app.ui.script.selected_take == Some(take.id.0);
        let label = tlf!("{number} – Take", number = take_box.full_label);
        response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, &label));
        app.auto.add_response(&format!("script.take.{}.metadata", take.id.0), &response, &label);
        let can_reorder = header.slate.takes.len() > 1 && ui.input(|i| i.modifiers.command && !i.modifiers.alt);
        if response.drag_started_by(egui::PointerButton::Primary) && can_reorder {
            app.ui.script.drag_take_number = Some(take.id.0);
        }
        let dragging = app.ui.script.drag_take_number == Some(take.id.0);
        if response.clicked() || (response.drag_started() && dragging) {
            activated = true;
            response.request_focus();
            app.ui.script.selected_slate = Some(header.id);
            app.ui.script.selected_take = Some(take.id.0);
            app.ui.script.selected_thumbnail = None;
            app.ui.script.selected_mark = None;
            app.ui.script.thumbnail_shuttle_count = 0;
        }
        if dragging || (can_reorder && response.hovered()) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if dragging {
            let target = response
                .interact_pointer_pos()
                .filter(|pos| clip.contains(*pos) && (pos.y - meta.center().y).abs() <= TAKE_NUMBER_H)
                .and_then(|pos| centers.iter().zip(&header.take_boxes).position(|(center, slot)| (pos.x - origin_x - center).abs() <= slot.column_width * 0.5))
                .filter(|&slot| slot != ordinal);
            if app.escape_cancel || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                app.ui.script.drag_take_number = None;
            } else if let Some(slot) = target {
                let edge = if slot < ordinal { -0.5 } else { 0.5 };
                let x = origin_x + centers[slot] + edge * header.take_boxes[slot].column_width;
                paint.vline(x, meta.y_range(), Stroke::new(2.0, app.tokens.accent));
                if response.drag_stopped() {
                    actions
                        .push(Action::Command("script.moveTake", json!({"item":app.ui.script.item, "take":take.id.0, "toTake":header.slate.takes[slot].id.0})));
                }
            }
        }
        let fill = if selected { app.tokens.hover } else { app.tokens.panel_bg };
        paint.rect_filled(meta, 2.0, fill);
        paint.rect_stroke(meta, 2.0, Stroke::new(if selected || response.has_focus() { 2.0 } else { 1.25 }, header.outline), egui::StrokeKind::Inside);
        let origin = meta.center() - take_box.text.size() * 0.5;
        paint.with_clip_rect(hit).galley(origin, Arc::clone(&take_box.text), app.tokens.text);
        preview_focus(app, ui, &response, header.id, take.id.0);
        header_menu(ui, &response).show(|ui| take_menu(app, ui, take, actions));
        response
            .on_hover_text(label)
            .on_hover_text(tl!("Left/Right changes the thumbnail frame. Hold to shuttle faster. Command-drag (Mac) or Ctrl-drag (Windows/Linux) to reorder."));
    }
    activated
}

fn take_menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, take: &ScriptTake, actions: &mut Vec<Action>) {
    if let Some(doc) = super::document(app).cloned()
        && let Some(slate) = doc.slates.iter().find(|slate| slate.takes.iter().any(|candidate| candidate.id == take.id))
        && slate.takes.len() > 1
    {
        let index = slate.takes.iter().position(|candidate| candidate.id == take.id).unwrap_or(0);
        let left = ui.add_enabled(index > 0, egui::Button::new(tl!("Move Left")));
        app.auto.add(&format!("script.take.{}.moveLeft", take.id.0), left.rect, "Move candle left");
        if left.clicked() {
            actions.push(Action::Command("script.moveTake", json!({"item":app.ui.script.item,"take":take.id.0,"direction":-1})));
            ui.close();
        }
        let right = ui.add_enabled(index + 1 < slate.takes.len(), egui::Button::new(tl!("Move Right")));
        app.auto.add(&format!("script.take.{}.moveRight", take.id.0), right.rect, "Move candle right");
        if right.clicked() {
            actions.push(Action::Command("script.moveTake", json!({"item":app.ui.script.item,"take":take.id.0,"direction":1})));
            ui.close();
        }
        ui.separator();
    }
    recovery::source_menu(app, ui, take, actions);
    ui.menu_button(tl!("Candle Color"), |ui| {
        for color in ScriptColor::ALL {
            if ui.selectable_label(take.color == color, crate::i18n::t(color.name())).clicked() {
                actions.push(Action::Command("script.setTakeStyle", json!({"item": app.ui.script.item, "take": take.id.0, "color": color.name()})));
                ui.close();
            }
        }
    });
    let selected_ids = super::document(app).map(|doc| selected_take_lines(doc, &app.ui.script, take));
    if let Some(ids) = selected_ids.filter(|ids| !ids.is_empty()) {
        let all_offscreen = ids.iter().all(|id| take.offscreen_lines.contains(id));
        if ui.button(if all_offscreen { tl!("Clear Offscreen") } else { tl!("Mark Offscreen") }).clicked() {
            toggle_offscreen(app, take, ids, actions);
            ui.close();
        }
    }
}

fn row_text_editor(app: &mut FilmcraftApp, ui: &mut egui::Ui, line: &ScriptLine, index: usize, edit_rect: Rect, actions: &mut Vec<Action>) {
    let edit_id = ui.scope_id().with(("script.line.edit", line.id.0));
    let pasted = if ui.memory(|memory| memory.has_focus(edit_id)) {
        ui.input_mut(|input| {
            let index = input.events.iter().position(|event| matches!(event, egui::Event::Paste(_)))?;
            match input.events.remove(index) {
                egui::Event::Paste(text) => Some(text),
                _ => None,
            }
        })
    } else {
        None
    };
    let paste_cursor = egui::text_edit::TextEditState::load(ui.ctx(), edit_id).and_then(|state| state.cursor.char_range());
    let font = super::layout::script_font(&app.ui.script);
    let editor = egui::TextEdit::singleline(&mut app.ui.script.edit_text).id(edit_id).font(font).margin(0).desired_width(edit_rect.width());
    let editor = if line.element.is_some() { editor.align(super::layout::row_alignment(line.element)) } else { editor };
    let response = crate::widgets::accessible_name(ui.put(edit_rect, editor), "Edit script line");
    app.auto.add_response(&format!("script.line.{}.edit", line.id.0), &response, "Edit script line");
    if response.changed() {
        app.ui.script.text_paste_revision = None;
    }
    if let Some(at) = app.ui.script.edit_caret.take()
        && let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), response.id)
    {
        state.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(at))));
        state.store(ui.ctx(), response.id);
        response.request_focus();
    }
    let cursor = egui::text_edit::TextEditState::load(ui.ctx(), response.id).and_then(|state| state.cursor.char_range());
    if let Some(text) = pasted {
        let (start, end) = paste_cursor.map_or_else(
            || {
                let end = app.ui.script.edit_text.chars().count();
                (end, end)
            },
            |range| {
                let a = usize::from(range.primary.index);
                let b = usize::from(range.secondary.index);
                (a.min(b), a.max(b))
            },
        );
        actions.push(Action::PasteText { line: line.id.0, text, start, end });
    } else if response.has_focus()
        && index > 0
        && ui.input(|input| input.key_pressed(egui::Key::Backspace))
        && cursor.is_some_and(|range| usize::from(range.primary.index) == 0 && usize::from(range.secondary.index) == 0)
    {
        actions.push(Action::MergeWithPrevious { line: line.id.0, text: app.ui.script.edit_text.clone() });
    } else if (response.has_focus() || response.lost_focus()) && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
        let at = cursor.map_or(app.ui.script.edit_text.chars().count(), |range| range.primary.index.into());
        actions.push(Action::SplitLine { line: line.id.0, text: app.ui.script.edit_text.clone(), at });
        app.ui.script.edit_line = None;
    } else if response.lost_focus() && !super::finish_script_fields(app) {
        response.request_focus();
    }
}

struct ConnectorLayout<'a> {
    column_centers: &'a [f32],
    line_indices: &'a HashMap<u64, usize>,
    tops: &'a [f32],
    base_y: f32,
    body: Rect,
}

fn paint_take_connectors(app: &FilmcraftApp, ui: &egui::Ui, slate_headers: &[SlateHeader<'_>], layout: ConnectorLayout<'_>) {
    let ConnectorLayout { column_centers, line_indices, tops, base_y, body } = layout;
    // Each take has its own connector from its number box to its candle.
    // During a drag, use the stepped preview rows so every connector stays attached.
    for header in slate_headers {
        let slate = header.slate;
        let shown_index =
            if app.ui.script.drag_slate == Some(header.id) { app.ui.script.drag_slate_target.unwrap_or(header.start_index) } else { header.start_index };
        let Some(&shown_top) = tops.get(shown_index).or_else(|| tops.get(header.start_index)) else { continue };
        let box_top = base_y + shown_top + header.pin_offset;
        let preview_y = if app.ui.script.drag_slate == Some(header.id) && app.ui.script.drag_slate_group { app.ui.script.drag_slate_delta.y } else { 0.0 };
        for (ordinal, take) in slate.takes.iter().enumerate() {
            let Some(&center) = column_centers.get(header.first_column + ordinal) else { continue };
            let Some((take_start, _)) = coverage_rows(&app.ui.script, take, line_indices) else { continue };
            let Some(&row_top) = tops.get(take_start) else { continue };
            let cx = body.min.x + center - app.ui.script.take_scroll;
            if cx < body.left() || cx > body.right() {
                continue;
            }
            let box_bottom = box_top - TAKE_HEADER_H + TAKE_NUMBER_H;
            let candle_top = base_y + row_top + preview_y;
            if (box_bottom - candle_top).abs() > 1.0 {
                ui.painter().with_clip_rect(body).line_segment([pos2(cx, box_bottom), pos2(cx, candle_top)], Stroke::new(1.0, header.outline));
            }
        }
    }
}

struct RowLabelLayout {
    left: Rect,
    scene_start: f32,
    text_inset: f32,
    index: usize,
}

fn row_labels(app: &mut FilmcraftApp, ui: &mut egui::Ui, line: &ScriptLine, layout: RowLabelLayout, foreground_click: &mut bool) {
    let RowLabelLayout { left, text_inset, scene_start, index } = layout;
    let t = app.tokens;
    let label_y = left.center().y;
    if app.ui.script.show_line_numbers.unwrap_or(true) {
        let number = (index + 1).to_string();
        let font = Tokens::ui(10.0);
        ui.painter().text(pos2(left.min.x + super::layout::ROW_NUMBER_INSET, label_y), Align2::LEFT_CENTER, number, font, t.text_dim.gamma_multiply(0.55));
    }
    let label_height = left.height().min(20.0) - 2.0;
    let page_rect = Rect::from_min_size(pos2(left.max.x, left.min.y + 1.0), vec2(52.0, label_height));
    let scene_rect = Rect::from_min_size(
        pos2(left.min.x + scene_start, left.min.y + 1.0),
        vec2((text_inset - scene_start - super::layout::SCENE_TRAILING_GAP).max(1.0), label_height),
    );
    if app.ui.script.edit_page == Some(line.id.0) {
        let response = ui.put(page_rect, egui::TextEdit::singleline(&mut app.ui.script.page_text).hint_text(tl!("Page")));
        *foreground_click |= response.clicked();
        let opening = app.ui.script.label_focus == Some(2);
        if opening {
            response.request_focus();
            app.ui.script.label_focus = None;
        }
        crate::widgets::select_all_on_focus(ui, &response, &app.ui.script.page_text);
        app.auto.add_response(&format!("script.page.{}.edit", line.id.0), &response, "Edit page label");
        if !opening
            && (response.lost_focus() || response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)))
            && !super::finish_script_fields(app)
        {
            response.request_focus();
        }
    } else if !app.ui.script.hide_page_numbers
        && let Some(page) = &line.page
    {
        let response = ui
            .put(
                page_rect,
                egui::Label::new(egui::RichText::new(page.trim()).italics().color(t.text_dim).size(10.5))
                    .halign(egui::Align::LEFT)
                    .truncate()
                    .sense(Sense::click()),
            )
            .on_hover_text(tl!("Double-click to edit Page"));
        *foreground_click |= response.clicked();
        app.auto.add(&format!("script.page.{}", line.id.0), response.rect, page.trim());
        if response.double_clicked() {
            select_line(&mut app.ui.script, line, false);
            app.ui.script.edit_page = Some(line.id.0);
            app.ui.script.label_focus = Some(2);
        }
    }
    if app.ui.script.edit_scene == Some(line.id.0) {
        let hint = tl!("Scene");
        let font = egui::TextStyle::Body.resolve(ui.style());
        let hint_width = ui.painter().layout_no_wrap(hint.to_owned(), font, t.text).size().x;
        let edit_width = scene_rect.width().max((hint_width + 2.0 * ui.spacing().button_padding.x).ceil());
        let edit_rect = Rect::from_min_size(scene_rect.min, vec2(edit_width, scene_rect.height()));
        let response = ui.put(edit_rect, egui::TextEdit::singleline(&mut app.ui.script.scene_text).hint_text(hint));
        *foreground_click |= response.clicked();
        let opening = app.ui.script.label_focus == Some(1);
        if opening {
            response.request_focus();
            app.ui.script.label_focus = None;
        }
        crate::widgets::select_all_on_focus(ui, &response, &app.ui.script.scene_text);
        app.auto.add_response(&format!("script.scene.{}.edit", line.id.0), &response, "Edit scene label");
        if !opening
            && (response.lost_focus() || response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)))
            && !super::finish_script_fields(app)
        {
            response.request_focus();
        }
    } else if let Some(scene) = &line.scene {
        let response = ui
            .put(
                scene_rect,
                egui::Label::new(egui::RichText::new(scene.trim()).italics().color(t.text_dim).font(super::layout::scene_font()))
                    .halign(egui::Align::LEFT)
                    .truncate()
                    .sense(Sense::click()),
            )
            .on_hover_text(tl!("Double-click to edit Scene"));
        *foreground_click |= response.clicked();
        app.auto.add(&format!("script.scene.{}", line.id.0), response.rect, scene.trim());
        if response.double_clicked() {
            select_line(&mut app.ui.script, line, false);
            app.ui.script.edit_scene = Some(line.id.0);
            app.ui.script.label_focus = Some(1);
        }
    }
}
