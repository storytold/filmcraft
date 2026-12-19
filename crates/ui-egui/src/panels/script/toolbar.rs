//! The Script toolbar: the document chooser, settings, the candle colour, labels, marks, search and the linked-take
//! chooser, in production's order over two rows.

use std::num::NonZeroU8;

use craft::behavior::{IconId, Mixed};
use craft::timeline::ui::ScriptView;
use craft::ui::bars::{Bar, BarKind};
use craft::ui::buttons::{Button, IconButton, SwitchMeaning, ToggleButton};
use craft::ui::choice::{Checkbox, Swatch};
use craft::ui::contract::{Bind, Entry, Props as _, Scroll, Show as _, ShowContainer as _};
use craft::ui::display::Text;
use craft::ui::form::Field;
use craft::ui::layout_components::{Row, Stack};
use craft::ui::menu::Menu;
use craft::ui::pickers::Select;
use craft::ui::popover::Popover;
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::env::UnitKind;
use craft::ui::style::TypeRole;
use craft::ui::text::{NumberField, TextField};
use craft::ui::value_drag::Slider;

use super::{
    Action, Arc, CANDLE_DISTANCE, FilmcraftApp, ItemId, MAX_CANDLE_W, MAX_ROW_SPACING, MAX_THUMB_W, MIN_CANDLE_W, MIN_THUMB_W, ScriptColor, ScriptDocument,
    ScriptLine, ScriptUi, candle_color_params, candle_distance, candle_width, current_line, guide, json, row_spacing, script_color, search_matches,
    select_line, select_source_match, selected_take_lines, source_matches, take_by_id, thumbnail_width,
};

/// The toolbar: a first row of the document and candle controls with the help button at its end, and a second row of
/// the search group; a pick in the document chooser opens that script in this pass.
pub(super) fn toolbar(app: &mut FilmcraftApp, ui: &mut egui::Ui, scripts: &[(ItemId, String)], doc: Option<&Arc<ScriptDocument>>, actions: &mut Vec<Action>) {
    // The bar wraps instead of scrolling, so its first row continues on a new line in a narrow panel, as production's.
    Bar::new(tl!("Script toolbar"), BarKind::Tool).rows(NonZeroU8::MIN.saturating_add(1)).wrap().automation_key("script.toolbar").show(ui, |ui, _| {
        Row::new().fill_width().show(ui, |ui, _| {
            Row::new().wrap(true).fill().show(ui, |ui, _| controls(app, ui, scripts, doc, actions));
            help(app, ui);
        });
        Row::new().wrap(true).fill_width().show(ui, |ui, _| search_row(app, ui, doc));
    });
}

/// The first row's controls, in production's order.
fn controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, scripts: &[(ItemId, String)], doc: Option<&Arc<ScriptDocument>>, actions: &mut Vec<Action>) {
    let entries: Vec<Entry<u64>> = scripts.iter().map(|(id, name)| Entry::new(id.0, name.clone()).key(id.0.to_string())).collect();
    let current = app.ui.script.item.unwrap_or(u64::MAX);
    if let Some(&item) = Select::new(tl!("Choose a script"), Bind::given(current), &entries)
        .placeholder(tl!("Choose a script"))
        .automation_key("script.document")
        .show(ui)
        .value()
    {
        // The chooser leaves the old document's pending edits behind, as production's does; a tab switch commits them.
        super::tabs::activate(app, Some(item));
    }
    settings(app, ui);
    if Button::new(tl!("New")).automation_key("script.new").show(ui).clicked() {
        actions.push(Action::Create);
    }
    if Button::new(tl!("Import Text…")).tooltip(tl!("Plain text .txt supported.")).automation_key("script.import").show(ui).clicked() {
        actions.push(Action::Import);
    }
    candle_color(app, ui, doc, actions);
    let Some(doc) = doc else { return };
    let line = current_line(doc, &app.ui.script).map(|line| line.id);
    for (key, label, scene, tooltip) in
        [("scene.add", "S#", true, tl!("Add or edit Scene on the selected line")), ("page.add", "P#", false, tl!("Add or edit Page on the selected line"))]
    {
        let clicked = Button::new(label).tooltip(tooltip).enabled(line.is_some()).automation_key(format!("script.{key}")).show(ui).clicked();
        if clicked && let Some(line) = current_line(doc, &app.ui.script) {
            edit_label(&mut app.ui.script, line, scene);
        }
    }
    jump(app, ui, doc, "scene", "Sc:", true);
    if app.ui.script.show_page_controls {
        jump(app, ui, doc, "page", "Pg:", false);
    }
    take_passes(app, ui, doc);
    if let (Some(line), Some(take)) = (current_line(doc, &app.ui.script), take_by_id(doc, app.ui.script.selected_take)) {
        let in_candle = doc
            .line_range(take.start_line, take.end_line)
            .is_some_and(|(start, end)| doc.line_index(line.id).is_some_and(|current| (start..=end).contains(&current)));
        // A pass on another candle owns the Source playhead until it stops.
        let other_pass = app.ui.script.screening.is_some_and(|pass| pass.take() != take.id.0);
        let can_mark = !other_pass && take.source.is_some() && in_candle;
        let tooltip = if other_pass {
            tl!("Stop the running take before marking another candle.")
        } else {
            tl!("Add a mark at the Source playhead; cues the selected candle's source if needed")
        };
        let mark = IconButton::new(IconSpec::svg(IconId::new("diamond")))
            .label(tl!("Mark this line at the Source playhead"))
            .tooltip(tooltip)
            .enabled(can_mark)
            .automation_key("script.mark.add")
            .show(ui);
        if mark.clicked() {
            actions.push(Action::AddMarkAtSelection);
        }
        let ids = selected_take_lines(doc, &app.ui.script, take);
        let all_offscreen = !ids.is_empty() && ids.iter().all(|id| take.offscreen_lines.contains(id));
        let offscreen = ToggleButton::new(tl!("Toggle off-screen passage"), Bind::given(all_offscreen))
            .icon(IconSpec::svg(IconId::new("zigzag")))
            .icon_only()
            .tooltip(tl!("Mark or clear the selected candle rows as off-screen"))
            .enabled(!ids.is_empty())
            .automation_key("script.offscreen.toggle")
            .show(ui);
        if offscreen.value().is_some() {
            actions.push(Action::ToggleOffscreenSelection);
        }
    }
}

/// Play take and Record script marks: each starts the selected take's pass in Source, switches a running pass to it, or
/// stops it, and shows on while the selected take's pass is of its kind. A pass on another candle keeps running until
/// one of these starts the selected take.
fn take_passes(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: &ScriptDocument) {
    let take = take_by_id(doc, app.ui.script.selected_take);
    let enabled = take.is_some_and(|take| !super::recovery::needs_rebind(app, take));
    let hint = if take.is_some() { tl!("Reconnect the candle’s source first.") } else { tl!("Select a candle first.") };
    let active = app.ui.script.screening.filter(|pass| take.is_some_and(|take| take.id.0 == pass.take()));
    for (record, id, name, tooltip) in [
        (false, "script.playTake", tl!("Play take"), tl!("Play the selected take in Source.")),
        (true, "script.recordMarks", tl!("Record script marks"), tl!("Play the take and click candle rows to time script marks.")),
    ] {
        let on = active.is_some_and(|pass| pass.recording == record);
        let tooltip = if !enabled {
            hint
        } else if on {
            tl!("Stop take playback")
        } else {
            tooltip
        };
        let mut button = ToggleButton::new(name, Bind::given(on))
            .icon(IconSpec::svg(IconId::new(if record { "circle_filled" } else { "play_filled" })))
            .on_icon(IconSpec::svg(IconId::new("square")))
            .icon_only()
            .tooltip(tooltip)
            .enabled(enabled)
            .automation_key(id);
        if record {
            button = button.meaning(SwitchMeaning::Record);
        }
        if button.show(ui).value().is_some()
            && let Err(error) = crate::menus::invoke_command(app, ui.ctx(), id, json!({}))
        {
            app.ui.status = error;
        }
    }
}

/// Opens the scene or page label editor on `line`, holding its current label.
fn edit_label(state: &mut ScriptUi, line: &ScriptLine, scene: bool) {
    state.label_line = Some(line.id.0);
    state.scroll_to_line = Some(line.id.0);
    state.edit_line = None;
    if scene {
        state.scene_text = line.scene.clone().unwrap_or_default();
        state.edit_scene = Some(line.id.0);
        state.edit_page = None;
    } else {
        state.page_text = line.page.clone().unwrap_or_default();
        state.edit_page = Some(line.id.0);
        state.edit_scene = None;
    }
    state.focus_editor = true;
}

/// The settings gear and the popover it opens: text and thumbnail size, the pre-roll, the two margins, row colours and
/// numbers, the page controls and the page numbers in the margin.
fn settings(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let gear = IconButton::new(IconSpec::svg(IconId::new("settings")))
        .label(tl!("Script settings"))
        .tooltip(tl!("Script settings"))
        .automation_key("script.settings")
        .show(ui);
    if gear.clicked() {
        app.ui.script.settings_open = !app.ui.script.settings_open;
    }
    let view = ScriptView::default();
    let mut size = f64::from(app.ui.script.font_size.unwrap_or(view.text_size));
    let mut width = f64::from(thumbnail_width(&app.ui.script));
    let mut spacing = f64::from(row_spacing(&app.ui.script));
    let mut candle = f64::from(candle_width(&app.ui.script));
    let mut distance = f64::from(candle_distance(&app.ui.script));
    let mut stripes = app.ui.script.show_row_colors.unwrap_or(view.stripes);
    let mut numbers = app.ui.script.show_line_numbers.unwrap_or(view.numbers);
    let mut preroll = app.session.prefs.playback.lined_script_preroll_seconds;
    let mut preroll_set = None;
    let state = &mut app.ui.script;
    let _ = Popover::new(tl!("Script settings"), Bind::bound(&mut state.settings_open)).opened_by(&gear.response).show(ui, |ui, _| {
        Stack::new().show(ui, |ui, _| {
            Field::new(tl!("Text size")).show(ui, |ui, _| {
                let out = Slider::new(Bind::bound(&mut size), 10.0..=24.0).label(tl!("Text size")).automation_key("script.settings.textSize").show(ui);
                if out.value().is_some() {
                    state.font_size = Some(size as f32);
                }
            });
            Field::new(tl!("Row spacing")).show(ui, |ui, _| {
                let shown = tlf!("{points} pt", points = spacing.round());
                let out = Slider::new(Bind::bound(&mut spacing), 0.0..=f64::from(MAX_ROW_SPACING))
                    .label(tl!("Row spacing"))
                    .step(1.0)
                    .value_text(shown)
                    .automation_key("script.settings.rowSpacing")
                    .show(ui);
                if out.value().is_some() {
                    state.row_spacing = Some(spacing.round().clamp(0.0, f64::from(MAX_ROW_SPACING)) as u8);
                }
            });
            Field::new(tl!("Thumbnail size")).show(ui, |ui, _| {
                let shown = tlf!("{width} px", width = width.round());
                let out = Slider::new(Bind::bound(&mut width), f64::from(MIN_THUMB_W)..=f64::from(MAX_THUMB_W))
                    .label(tl!("Thumbnail size"))
                    .step(1.0)
                    .value_text(shown)
                    .tooltip(tl!("Thumbnail width; picture keeps a 16:9 aspect ratio"))
                    .automation_key("script.settings.thumbnailSize")
                    .show(ui);
                if out.value().is_some() {
                    state.thumbnail_width = Some(width.round() as f32);
                }
            });
            Field::new(tl!("Candle width")).show(ui, |ui, _| {
                let shown = tlf!("{points} pt", points = candle.round());
                let out = Slider::new(Bind::bound(&mut candle), f64::from(MIN_CANDLE_W)..=f64::from(MAX_CANDLE_W))
                    .label(tl!("Candle width"))
                    .step(1.0)
                    .value_text(shown)
                    .automation_key("script.settings.candleWidth")
                    .show(ui);
                if out.value().is_some() {
                    state.candle_width = Some(candle.round() as f32);
                }
            });
            Field::new(tl!("Candle distance")).show(ui, |ui, _| {
                let (least, most) = (f64::from(*CANDLE_DISTANCE.start()), f64::from(*CANDLE_DISTANCE.end()));
                let shown = tlf!("{points} pt", points = distance.round());
                let out = Slider::new(Bind::bound(&mut distance), least..=most)
                    .label(tl!("Candle distance"))
                    .step(1.0)
                    .value_text(shown)
                    .tooltip(tl!("Space between the outer edges of script marks on adjacent takes."))
                    .automation_key("script.settings.candleDistance")
                    .show(ui);
                if out.value().is_some() {
                    state.candle_distance = Some(distance.round().clamp(least, most) as u8);
                }
            });
            Field::new(tl!("Pre-Roll Playback")).show(ui, |ui, _| {
                let shown = tlf!("{seconds} s", seconds = format!("{preroll:.1}"));
                let out = Slider::new(Bind::bound(&mut preroll), 0.0..=5.0)
                    .label(tl!("Pre-Roll Playback"))
                    .step(0.1)
                    .value_text(shown)
                    .tooltip(tl!("Cue Source this many seconds before a script mark or candle row."))
                    .automation_key("script.settings.preroll")
                    .show(ui);
                if out.value().is_some() {
                    preroll_set = Some(preroll);
                }
            });
            for (key, label, range, left) in [("leftMargin", tl!("Left margin"), 54.0..=600.0, true), ("wrapMargin", tl!("Wrap margin"), 180.0..=1600.0, false)]
            {
                let stored = if left { state.text_inset } else { state.text_column_width };
                let mut value = stored.map(f64::from);
                let out = NumberField::new(label, Bind::bound(&mut value))
                    .select_on_focus()
                    .range(range)
                    .unit_kind(UnitKind::Pixels)
                    .automation_key(format!("script.settings.{key}"))
                    .show(ui);
                if out.edit.value().is_some() {
                    let value = value.map(|value| value as f32);
                    if left {
                        state.text_inset = value;
                    } else {
                        state.text_column_width = value;
                    }
                }
            }
            let _ = Checkbox::new(Bind::bound(&mut state.keep_thumbnails_visible))
                .label(tl!("Keep setup thumbnails visible while scrolling"))
                .automation_key("script.settings.keepThumbnailsVisible")
                .show(ui);
            if Checkbox::new(Bind::bound(&mut stripes)).label(tl!("Show row colors")).automation_key("script.settings.rowColors").show(ui).value().is_some() {
                state.show_row_colors = Some(stripes);
            }
            if Checkbox::new(Bind::bound(&mut numbers)).label(tl!("Show line numbers")).automation_key("script.settings.lineNumbers").show(ui).value().is_some()
            {
                state.show_line_numbers = Some(numbers);
            }
            let _ = Checkbox::new(Bind::bound(&mut state.show_page_controls))
                .label(tl!("Show page controls"))
                .automation_key("script.settings.showPageControls")
                .show(ui);
            let _ = Checkbox::new(Bind::bound(&mut state.hide_page_numbers))
                .label(tl!("Hide page numbers in the right margin"))
                .automation_key("script.settings.hidePageNumbers")
                .show(ui);
        });
    });
    if let Some(seconds) = preroll_set {
        super::command(app, "prefs.set", json!({"key": "playback.linedScriptPrerollSeconds", "value": seconds}));
    }
}

/// The candle colour: a click paints the selected candle rows; a right click opens the palette of every colour.
fn candle_color(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: Option<&Arc<ScriptDocument>>, actions: &mut Vec<Action>) {
    let paint = app.ui.script.paint_color;
    let swatch = Swatch::optional(crate::i18n::t(paint.name()), Mixed::Same(script_color(app, paint)))
        .tooltip(tl!("Set selected candle rows to the current color; right-click for palette"))
        .automation_key("script.color.apply")
        .show(ui);
    let mut picked = None;
    let _ = Menu::context(tl!("Candle color"), &swatch.response).show(ui, |ui, body| {
        for colors in ScriptColor::ALL.chunks(9) {
            Row::new().show(ui, |ui, _| {
                for &color in colors {
                    let name = crate::i18n::t(color.name());
                    let out = Swatch::optional(name, Mixed::Same(script_color(app, color)))
                        .tooltip(name)
                        .automation_key(format!("script.color.{}", color.name().to_lowercase()))
                        .show(ui);
                    if out.clicked {
                        picked = Some(color);
                    }
                }
            });
        }
        if picked.is_some() {
            body.request_close();
        }
    });
    if let Some(color) = picked {
        app.ui.script.paint_color = color;
    }
    if !swatch.clicked {
        return;
    }
    let Some(doc) = doc else { return };
    let Some(take) = take_by_id(doc, app.ui.script.selected_take) else { return };
    if let Some(params) = candle_color_params(&app.ui.script, doc, take) {
        actions.push(Action::Command("script.setTakeStyle", params));
    }
}

/// A jump select over the rows labelled with a scene (or a page), every such row in row order even where labels
/// repeat, since they are distinct places; it shows the label at or above the current row, and a pick selects that row.
fn jump(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: &ScriptDocument, key: &str, caption: &str, scene: bool) {
    let label = |line: &ScriptLine| row_label(line, scene).is_some();
    let entries: Vec<Entry<u64>> = doc
        .lines
        .iter()
        .filter_map(|line| Some(Entry::new(line.id.0, row_label(line, scene)?.to_owned()).full_key(format!("script.{key}.option.{}", line.id.0))))
        .collect();
    let shown = current_line(doc, &app.ui.script)
        .and_then(|line| doc.line_index(line.id))
        .and_then(|index| doc.lines.get(..=index))
        .and_then(|above| above.iter().rev().find(|line| label(line)))
        .map_or(u64::MAX, |line| line.id.0);
    Row::new().show(ui, |ui, _| {
        Text::new(caption.to_owned()).show(ui);
        let picked = Select::new(tlf!("Jump to {caption} label", caption), Bind::given(shown), &entries)
            .placeholder("—")
            .automation_key(format!("script.{key}.combo"))
            .show(ui)
            .value()
            .copied();
        if let Some(line) = picked.and_then(|id| doc.lines.iter().find(|line| line.id.0 == id)) {
            select_line(&mut app.ui.script, line, false);
            app.ui.script.scroll_to_line = Some(line.id.0);
        }
    });
}

/// `line`'s scene label (or its page label), trimmed; `None` when it has none.
fn row_label(line: &ScriptLine, scene: bool) -> Option<&str> {
    if scene { line.scene.as_deref() } else { line.page.as_deref() }.map(str::trim).filter(|value| !value.is_empty())
}

/// The help button at the first row's end and its popover, which its button opens and closes: Show Help script, which
/// shows Help's practice script and closes the popover, over the guide.
fn help(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let button = Button::new("?").tooltip(tl!("Script help")).automation_key("script.help").show(ui);
    if button.clicked() {
        app.ui.script.help_open = !app.ui.script.help_open;
    }
    let (mut show_script, mut opened_guide) = (false, false);
    let popover = Popover::new(tl!("Script help"), Bind::bound(&mut app.ui.script.help_open)).opened_by(&button.response);
    let _ = popover.show(ui, |ui, _| {
        Stack::new().scroll(Scroll::vertical()).show(ui, |ui, _| {
            show_script = Button::new(tl!("Show Help script")).automation_key("script.help.showScript").show(ui).clicked();
            opened_guide = guide(ui, "script.help.guide", "script.help.openGuide");
        });
    });
    // The guide opens in the browser; the popover closes behind it.
    if opened_guide {
        app.ui.script.help_open = false;
    }
    if show_script && super::finish_script_fields(app) {
        app.ui.script.help_open = false;
        super::tabs::activate(app, None);
    }
}

/// The second row: Find in Script with its steps and count, the linked-take chooser and the current line.
fn search_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: Option<&Arc<ScriptDocument>>) {
    Text::new(tl!("Find in Script")).show(ui);
    let query = app.ui.script.search.clone();
    let field = TextField::search(tl!("Find in Script"), Bind::bound(&mut app.ui.script.search))
        .placeholder(tl!("Search text"))
        .submits()
        .automation_key("script.search")
        .show(ui);
    if let Some(doc) = doc {
        if app.ui.script.search != query {
            // A new query starts at its first match, which the canvas brings into view.
            app.ui.script.search_results = search_matches(doc, &app.ui.script.search);
            app.ui.script.search_result_index = 0;
            if let Some(line) = app.ui.script.search_results.first().and_then(|id| doc.lines.iter().find(|line| line.id.0 == *id)) {
                select_line(&mut app.ui.script, line, false);
                app.ui.script.scroll_to_line = Some(line.id.0);
            } else if !app.ui.script.search.is_empty() {
                app.ui.script.selected_lines = None;
            }
        }
        let count = app.ui.script.search_results.len();
        if !app.ui.script.search.is_empty() {
            let previous = IconButton::new(IconSpec::svg(IconId::new("chevron_left")))
                .label(tl!("Previous match"))
                .tooltip(tl!("Previous match (Shift+Enter)"))
                .enabled(count > 0)
                .automation_key("script.search.previous")
                .show(ui);
            let next = IconButton::new(IconSpec::svg(IconId::new("chevron_right")))
                .label(tl!("Next match"))
                .tooltip(tl!("Next match (Enter)"))
                .enabled(count > 0)
                .automation_key("script.search.next")
                .show(ui);
            let backwards = previous.clicked() || (field.submitted && field.submit_mods.shift);
            if count > 0 && (previous.clicked() || next.clicked() || field.submitted) {
                let index = &mut app.ui.script.search_result_index;
                *index = if backwards { (*index + count - 1) % count } else { (*index + 1) % count };
                let found = app.ui.script.search_results.get(*index).and_then(|id| doc.lines.iter().find(|line| line.id.0 == *id));
                if let Some(line) = found {
                    select_line(&mut app.ui.script, line, false);
                    app.ui.script.scroll_to_line = Some(line.id.0);
                }
            }
            let status =
                if count == 0 { tl!("No matches").to_owned() } else { tlf!("{current} of {count}", current = app.ui.script.search_result_index + 1, count) };
            Text::new(status).automation_key("script.search.count").show(ui);
        }
    }
    if let Some(source) = app.ui.script.find_source {
        let matches = source_matches(app, ItemId(source));
        let entries: Vec<Entry<usize>> =
            matches.iter().enumerate().map(|(at, entry)| Entry::new(at, entry.label.clone()).key(format!("{}.{}", entry.item.0, entry.take))).collect();
        let name = tlf!("Choose linked take ({count})", count = matches.len());
        let picked =
            Select::new(name.clone(), Bind::given(usize::MAX), &entries).placeholder(name).automation_key("script.findSource").show(ui).value().copied();
        // the open row or label edit is saved before the chosen take's script opens; one that cannot be saved keeps
        // the editor on this script
        if let Some(entry) = picked.and_then(|at| matches.get(at))
            && super::finish_script_fields(app)
        {
            select_source_match(app, entry);
            app.ui.script.find_source = None;
        }
    }
    if let Some(doc) = doc
        && let Some(index) = current_line(doc, &app.ui.script).and_then(|line| doc.line_index(line.id))
    {
        Text::new(tlf!("Line {current} of {total}", current = index + 1, total = doc.lines.len())).role(TypeRole::Caption).show(ui);
    }
}
