//! The Script toolbar: the document chooser, settings, the candle colour, labels, marks, search and the linked-take
//! chooser, in production's order over two rows.

use std::collections::HashMap;
use std::num::NonZeroU8;

use craft::behavior::{IconId, Mixed};
use craft::timeline::ui::ScriptView;
use craft::ui::bars::{Bar, BarKind};
use craft::ui::buttons::{Button, IconButton, SwitchMeaning, ToggleButton};
use craft::ui::choice::{Checkbox, Swatch};
use craft::ui::contract::{Bind, Entry, Props as _, Scroll, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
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
use filmcraft_project::ItemKind;
use filmcraft_time::Tick;

use super::{
    Action, Arc, CANDLE_DISTANCE, FilmcraftApp, ItemId, MAX_CANDLE_W, MAX_ROW_SPACING, MAX_THUMB_W, MIN_CANDLE_W, MIN_THUMB_W, ScriptColor, ScriptDocument,
    ScriptLine, ScriptMode, ScriptUi, candle_color_params, candle_distance, candle_width, current_line, guide, json, row_spacing, script_color, search_matches,
    select_line, select_source_match, selected_range, selected_take_lines, source_matches, take_by_id, thumbnail_width,
};
use serde_json::Value;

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
    settings(app, ui, doc.map(|doc| doc.as_ref()));
    if Button::new(tl!("New")).automation_key("script.new").show(ui).clicked() {
        actions.push(Action::Create);
    }
    if Button::new(tl!("Import Text…")).tooltip(tl!("Plain text .txt and Markdown .md supported.")).automation_key("script.import").show(ui).clicked() {
        actions.push(Action::Import);
    }
    if Button::new(tl!("Teleprompter"))
        .tooltip(tl!("Show the script in teleprompter view with the target timer"))
        .automation_key("script.teleprompter.open")
        .show(ui)
        .clicked()
    {
        super::teleprompter::open(app);
    }
    candle_color(app, ui, doc, actions);
    let Some(doc) = doc else { return };
    let social = doc.mode == ScriptMode::SocialMedia;
    if ToggleButton::new(tl!("Social media"), Bind::given(social))
        .tooltip(tl!("Switch between Lined Script and Social Media Script roles"))
        .automation_key("script.mode")
        .show(ui)
        .value()
        .is_some()
    {
        actions.push(Action::Command("script.setMode", json!({"item": app.ui.script.item, "mode": if social {"lined"} else {"socialMedia"}})));
    }
    if social {
        social_controls(app, ui, doc, actions);
    } else {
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

/// The value of `ScriptUi::target_sequence` that targets every sequence holding outputs for the
/// script instead of the active or a named sequence.
const ALL_SEQUENCES: u64 = u64::MAX;

/// The project sequence the social controls target, when one is named and still exists.
fn target_sequence_id(app: &FilmcraftApp) -> Option<u64> {
    app.ui.script.target_sequence.filter(|id| *id != ALL_SEQUENCES && app.session.project.sequence(ItemId(*id)).is_some())
}

/// Command parameters naming the script and, unless the active sequence is targeted, the chosen
/// sequence or `targets: "all"` when the command supports it.
fn output_params(app: &FilmcraftApp, item: Option<u64>, all_targets: bool) -> Value {
    let mut params = json!({"item": item});
    if all_targets && app.ui.script.target_sequence == Some(ALL_SEQUENCES) {
        params["targets"] = json!("all");
    } else if let Some(id) = target_sequence_id(app) {
        params["sequence"] = json!(id);
    }
    params
}

/// The role presets of a social-media script, shown in the toolbar selector and translated for display.
const ROLE_PRESETS: [&str; 7] = ["Hook", "Intro", "Chapter", "Key point", "B-roll", "CTA", "Outro"];

fn role_label(role: &str) -> String {
    match role {
        "Hook" => tl!("Hook").to_string(),
        "Intro" => tl!("Intro").to_string(),
        "Chapter" => tl!("Chapter").to_string(),
        "Key point" => tl!("Key point").to_string(),
        "B-roll" => tl!("B-roll").to_string(),
        "CTA" => tl!("CTA").to_string(),
        "Outro" => tl!("Outro").to_string(),
        other => other.to_string(),
    }
}

/// Whether `source` can be linked to a script line: media, a resolvable subclip or a multicamera sequence.
fn media_source_usable(app: &FilmcraftApp, source: ItemId) -> bool {
    app.session.project.item(source).is_some_and(|item| match &item.kind {
        ItemKind::Media(_) => true,
        ItemKind::Subclip { .. } => app.session.project.resolve_media(source).is_some(),
        ItemKind::Sequence(sequence) => sequence.multicam.is_some(),
        _ => false,
    })
}

/// The first selected Project item that can be linked to a script line.
fn selected_link_source(app: &FilmcraftApp) -> Option<ItemId> {
    app.session.state.project_selection.iter().copied().find(|source| media_source_usable(app, *source))
}

/// Whether the active or chosen target sequence already holds B-roll clips linked to `item`.
fn sequence_has_linked_broll(app: &FilmcraftApp, item: Option<u64>) -> bool {
    let Some(item) = item else { return false };
    let target = target_sequence_id(app).map(ItemId).or(app.session.state.active_sequence);
    let Some(seq) = target.and_then(|id| app.session.project.sequence(id)) else { return false };
    seq.all_tracks().any(|track| track.items.iter().any(|clip| clip.script.is_some_and(|link| link.script == ItemId(item))))
}

/// The linked-media label of the selected script line.
fn media_status_text(app: &FilmcraftApp, line: Option<&ScriptLine>) -> String {
    match line.and_then(|line| line.media.as_ref()) {
        None => tl!("No linked media").to_string(),
        Some(link) if link.source.is_some_and(|source| media_source_usable(app, source)) => {
            tlf!("Linked media: {name}", name = link.source_name)
        }
        Some(link) => tlf!("Missing media: {name}", name = link.source_name),
    }
}

/// The shooting-plan summary line.
fn plan_summary(plan: &Value) -> String {
    let count = |key: &str| plan["counts"][key].as_u64().unwrap_or(0);
    tlf!(
        "{lines} lines · {broll} B-roll · {shot}/{lines} shot · {linked} linked · {missing} missing",
        lines = count("lines"),
        broll = count("broll"),
        shot = count("shot"),
        linked = count("linked"),
        missing = count("missing"),
    )
}

/// The media root item and source time a plan entry's thumbnail shows: an explicit `sourceIn`,
/// else a subclip's start or the clip's mark In (or the sequence's mark In), resolving subclips to
/// their parent media.
fn plan_thumbnail_target(project: &filmcraft_project::Project, entry: &Value) -> Option<(ItemId, Tick)> {
    let source = ItemId(entry["source"].as_u64()?);
    let resolved = project.resolve_media(source);
    let item = resolved.map_or(source, |(root, _, _)| root);
    let explicit = entry["sourceIn"].as_i64().map(Tick);
    let time = explicit
        .or_else(|| resolved.and_then(|(_, media, range)| range.map(|range| range.start).or(media.mark_in)))
        .or_else(|| match &project.item(source)?.kind {
            ItemKind::Sequence(sequence) => sequence.mark_in,
            _ => None,
        })
        .unwrap_or(Tick::ZERO);
    Some((item, time))
}

/// Thumbnails of the shooting plan's linked media, keyed by script line, with the alt text name.
fn plan_thumbnails(app: &mut FilmcraftApp, ctx: &egui::Context, plan: &Value) -> HashMap<u64, (egui::TextureId, String)> {
    let mut wanted = Vec::new();
    {
        let project = &app.session.project;
        for entry in plan["lines"].as_array().into_iter().flatten() {
            if entry["status"].as_str() != Some("linked") {
                continue;
            }
            let Some(line) = entry["line"].as_u64() else { continue };
            if let Some((item, time)) = plan_thumbnail_target(project, entry) {
                wanted.push((line, item, time, entry["sourceName"].as_str().unwrap_or("").to_owned()));
            }
        }
    }
    let mut pictures = HashMap::new();
    let mut pending = false;
    for (line, item, time, name) in wanted {
        match app.thumbnail(ctx, item, time, 64) {
            Some((texture, _)) => {
                pictures.insert(line, (texture, name));
            }
            None => pending = true,
        }
    }
    if pending {
        ctx.request_repaint();
    }
    pictures
}

/// One shooting-plan entry: its time span, role and text, then its linked media or missing state.
fn plan_line_label(entry: &Value) -> String {
    let role = entry["role"].as_str().unwrap_or("");
    let text = entry["text"].as_str().unwrap_or("");
    let heading = if role.is_empty() { text.to_owned() } else { format!("{role}: {text}") };
    let time = tlf!(
        "{start} s – {end} s · {seconds} s",
        start = format!("{:.1}", entry["startSeconds"].as_f64().unwrap_or(0.0)),
        end = format!("{:.1}", entry["endSeconds"].as_f64().unwrap_or(0.0)),
        seconds = format!("{:.1}", entry["seconds"].as_f64().unwrap_or(0.0)),
    );
    let status = match entry["status"].as_str().unwrap_or("unlinked") {
        "linked" => tlf!("Media: {name}", name = entry["sourceName"].as_str().unwrap_or("")),
        "missing" => tlf!("Missing media: {name}", name = entry["sourceName"].as_str().unwrap_or("")),
        _ => tl!("No linked media").to_string(),
    };
    tlf!("{time} · {heading} — {status}", time = time, heading = heading, status = status)
}

/// Suggested project media for unlinked B-roll lines; each candidate is linked only when the user
/// presses its own Link button.
fn suggest_media_controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, item: Option<u64>, actions: &mut Vec<Action>) {
    let suggest = Button::new(tl!("Suggest media"))
        .tooltip(tl!("Suggest Project media for unlinked B-roll lines from their text, role and linked media; choose a match to link it"))
        .automation_key("script.suggestMedia.open")
        .show(ui);
    if suggest.clicked() {
        app.ui.script.suggest_media_open = !app.ui.script.suggest_media_open;
    }
    let open_state = app.ui.script.suggest_media_open;
    let suggestions = if open_state { item.and_then(|item| app.session.execute("script.suggestMedia", json!({"item": item})).ok()) } else { None };
    let mut open = open_state;
    let mut links = Vec::new();
    let _ = Popover::new(tl!("Media suggestions"), Bind::bound(&mut open)).opened_by(&suggest.response).show(ui, |ui, _| {
        if let Some(result) = &suggestions {
            Stack::new().scroll(Scroll::vertical()).show(ui, |ui, _| {
                let count = result["count"].as_u64().unwrap_or(0);
                let lines = result["lineCount"].as_u64().unwrap_or(0);
                Text::new(tlf!("{count} suggested media for {lines} B-roll line(s)", count = count, lines = lines))
                    .automation_key("script.suggestMedia.summary")
                    .show(ui);
                if result["suggestions"].as_array().is_none_or(Vec::is_empty) {
                    Text::new(tl!("No media suggestions")).shade(Shade::Muted).automation_key("script.suggestMedia.none").show(ui);
                }
                for row in result["suggestions"].as_array().into_iter().flatten() {
                    let line = row["line"].as_u64().unwrap_or(0);
                    let role = row["role"].as_str().unwrap_or("");
                    let text = row["text"].as_str().unwrap_or("");
                    let heading = if role.is_empty() { text.to_owned() } else { format!("{role}: {text}") };
                    Text::new(heading).role(TypeRole::BodyStrong).automation_key(format!("script.suggestMedia.line.{line}")).show(ui);
                    let candidates = row["candidates"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                    if candidates.is_empty() {
                        Text::new(tl!("No matching media")).shade(Shade::Muted).automation_key(format!("script.suggestMedia.empty.{line}")).show(ui);
                    }
                    for candidate in candidates {
                        let source = candidate["item"].as_u64().unwrap_or(0);
                        let name = candidate["name"].as_str().unwrap_or("");
                        let reasons = candidate["reasons"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" · ");
                        let label = if reasons.is_empty() { name.to_owned() } else { format!("{name} — {reasons}") };
                        ui.horizontal(|ui| {
                            Text::new(label).automation_key(format!("script.suggestMedia.candidate.{line}.{source}")).show(ui);
                            if Button::new(tl!("Link this media"))
                                .variant(craft::theme::Variant::GHOST)
                                .automation_key(format!("script.suggestMedia.link.{line}.{source}"))
                                .show(ui)
                                .clicked()
                            {
                                links.push((line, source));
                            }
                        });
                    }
                }
            });
        }
    });
    app.ui.script.suggest_media_open = open;
    for (line, source) in links {
        actions.push(Action::LinkMedia { line, source });
    }
}

/// Media link buttons, the selected line's linked-media status and the shooting-plan popover.
fn media_controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, current: Option<&ScriptLine>, actions: &mut Vec<Action>) {
    let selected_source = selected_link_source(app);
    let link = Button::new(tl!("Link media"))
        .tooltip(tl!("Link the selected Project clip to the selected script line"))
        .enabled(current.is_some() && selected_source.is_some())
        .automation_key("script.linkMedia")
        .show(ui);
    if link.clicked()
        && let (Some(line), Some(source)) = (current, selected_source)
    {
        actions.push(Action::LinkMedia { line: line.id.0, source: source.0 });
    }
    let unlink = Button::new(tl!("Unlink media"))
        .tooltip(tl!("Clear the media linked to the selected script line"))
        .enabled(current.is_some_and(|line| line.media.is_some()))
        .automation_key("script.unlinkMedia")
        .show(ui);
    if unlink.clicked()
        && let Some(line) = current
    {
        actions.push(Action::Command("script.unlinkMedia", json!({"item": app.ui.script.item, "line": line.id.0})));
    }
    Text::new(media_status_text(app, current)).automation_key("script.mediaStatus").show(ui);
    suggest_media_controls(app, ui, app.ui.script.item, actions);

    // The shooting plan: line order, roles, cumulative timing and linked media state.
    let plan_button = Button::new(tl!("Shooting plan"))
        .tooltip(tl!("Review the script timing and linked media as a shooting plan"))
        .automation_key("script.shootingPlan.open")
        .show(ui);
    if plan_button.clicked() {
        app.ui.script.shooting_plan_open = !app.ui.script.shooting_plan_open;
    }
    let plan_open = app.ui.script.shooting_plan_open;
    let item = app.ui.script.item;
    let plan_value = if plan_open { item.and_then(|item| app.session.execute("script.shootingPlan", json!({"item": item})).ok()) } else { None };
    let ctx = ui.ctx().clone();
    let pictures = plan_value.as_ref().map(|plan| plan_thumbnails(app, &ctx, plan)).unwrap_or_default();
    let mut open = plan_open;
    let mut shot_changes = Vec::new();
    let mut copy_clicked = false;
    let _ = Popover::new(tl!("Shooting plan"), Bind::bound(&mut open)).opened_by(&plan_button.response).show(ui, |ui, _| {
        if let Some(plan) = &plan_value {
            Stack::new().scroll(Scroll::vertical()).show(ui, |ui, _| {
                if Button::new(tl!("Copy shooting plan")).automation_key("script.shootingPlan.copy").show(ui).clicked() {
                    copy_clicked = true;
                }
                Text::new(plan_summary(plan)).automation_key("script.shootingPlan.summary").show(ui);
                for entry in plan["lines"].as_array().into_iter().flatten() {
                    let line = entry["line"].as_u64().unwrap_or(0);
                    ui.horizontal(|ui| {
                        if let Some((texture, name)) = pictures.get(&line) {
                            let size = egui::vec2(64.0, 36.0);
                            ui.add(egui::Image::new((*texture, size)).fit_to_exact_size(size).alt_text(name.clone()));
                        }
                        let mut shot = entry["shot"].as_bool().unwrap_or(false);
                        if Checkbox::new(Bind::bound(&mut shot))
                            .label(tl!("Shot"))
                            .automation_key(format!("script.shootingPlan.shot.{line}"))
                            .show(ui)
                            .value()
                            .is_some()
                        {
                            shot_changes.push((line, shot));
                        }
                        Text::new(plan_line_label(entry)).automation_key(format!("script.shootingPlan.line.{line}")).show(ui);
                    });
                }
            });
        }
    });
    app.ui.script.shooting_plan_open = open;
    if copy_clicked {
        actions.push(Action::CopyShootingPlan);
        app.ui.script.shooting_plan_open = false;
    }
    for (line, shot) in shot_changes {
        actions.push(Action::Command("script.setShot", json!({"item": item, "line": line, "shot": shot})));
    }
}

/// Social-media script controls: the selected lines' role selector, linked media, shooting plan,
/// creating timeline markers and generating/inserting outputs from the script's non-empty lines.
fn social_controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: &ScriptDocument, actions: &mut Vec<Action>) {
    let selected = selected_range(doc, app.ui.script.selected_lines).map(|(first, last)| (doc.lines[first].id, doc.lines[last].id));
    let current = current_line(doc, &app.ui.script);
    let current_role = current.and_then(|line| line.role.as_deref()).unwrap_or("");
    let preset_of = |role: &str| ROLE_PRESETS.iter().position(|preset| preset.eq_ignore_ascii_case(role)).map(|index| index as u64 + 1).unwrap_or(0);
    let custom_id = ROLE_PRESETS.len() as u64 + 1;
    let custom = !current_role.is_empty() && preset_of(current_role) == 0;
    let shown = if custom { custom_id } else { preset_of(current_role) };
    let mut entries = vec![Entry::new(0u64, tl!("No role").to_string()).full_key("script.role.option.0")];
    for (index, role) in ROLE_PRESETS.iter().enumerate() {
        entries.push(Entry::new(index as u64 + 1, role_label(role)).full_key(format!("script.role.option.{}", index + 1)));
    }
    if custom {
        entries.push(Entry::new(custom_id, current_role.to_owned()).full_key(format!("script.role.option.{custom_id}")));
    }
    if let Some(picked) =
        Select::new(tl!("Line role"), Bind::given(shown), &entries).placeholder(tl!("No role")).automation_key("script.role").show(ui).value().copied()
        && picked != shown
        && let Some((first, last)) = selected
    {
        let role = picked.checked_sub(1).and_then(|index| ROLE_PRESETS.get(usize::try_from(index).ok()?)).copied();
        actions.push(Action::Command("script.setRole", json!({"item": app.ui.script.item, "line": first.0, "endLine": last.0, "role": role})));
    }

    // Link the selected Project clip to the selected line, drop project clips onto rows in the script,
    // and show the line's linked media or missing state.
    media_controls(app, ui, current, actions);

    // Target sequence for generated markers, captions and text clips (and multi-sequence sync).
    let mut sequences: Vec<(u64, String)> =
        app.session.project.sequences().filter_map(|item| item.as_sequence().map(|_| (item.id.0, item.name.clone()))).collect();
    sequences.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()).then(a.0.cmp(&b.0)));
    let mut target_entries = vec![
        Entry::new(0u64, tl!("Active sequence").to_string()).full_key("script.targetSequence.option.active"),
        Entry::new(1u64, tl!("All generated sequences").to_string()).full_key("script.targetSequence.option.all"),
    ];
    for (id, name) in &sequences {
        target_entries.push(Entry::new(id.saturating_add(2), name.clone()).full_key(format!("script.targetSequence.option.sequence.{id}")));
    }
    let target_current = match app.ui.script.target_sequence {
        None => 0,
        Some(ALL_SEQUENCES) => 1,
        Some(id) if app.session.project.sequence(ItemId(id)).is_some() => id.saturating_add(2),
        Some(_) => 0,
    };
    if let Some(picked) = Select::new(tl!("Target sequence"), Bind::given(target_current), &target_entries)
        .placeholder(tl!("Active sequence"))
        .automation_key("script.targetSequence")
        .show(ui)
        .value()
        .copied()
        && picked != target_current
    {
        app.ui.script.target_sequence = match picked {
            0 => None,
            1 => Some(ALL_SEQUENCES),
            value => value.checked_sub(2),
        };
    }

    // Per-line target duration (an override over the role or default duration).
    let line_seconds = Some(current.map_or(doc.default_duration_seconds, |line| doc.line_seconds(line)));
    let line_out = NumberField::new(tl!("Target duration"), Bind::given(line_seconds))
        .range(0.1..=3600.0)
        .unit_kind(UnitKind::Seconds)
        .tooltip(tl!("Target duration of the selected script line; overrides its role duration"))
        .automation_key("script.lineDuration")
        .show(ui);
    if let Some(seconds) = line_out.edit.events.landed().copied().flatten()
        && let Some((first, last)) = selected
    {
        let seconds = seconds.clamp(0.1, 3600.0);
        actions.push(Action::Command("script.setLineDuration", json!({"item": app.ui.script.item, "line": first.0, "endLine": last.0, "seconds": seconds})));
    }
    if current.and_then(|line| line.target_seconds).is_some()
        && Button::new(tl!("Use pacing default"))
            .variant(craft::theme::Variant::GHOST)
            .tooltip(tl!("Clear this line's own duration and inherit its role or the default"))
            .automation_key("script.lineDuration.clear")
            .show(ui)
            .clicked()
        && let Some((first, last)) = selected
    {
        actions.push(Action::Command("script.setLineDuration", json!({"item": app.ui.script.item, "line": first.0, "endLine": last.0, "seconds": null})));
    }

    // Per-role target duration for the selected line's role.
    if let Some(role) = current.and_then(|line| line.role.as_deref()) {
        let role_seconds = Some(doc.role_durations.get(role).copied().unwrap_or(doc.default_duration_seconds));
        let role_out = NumberField::new(tl!("Role target"), Bind::given(role_seconds))
            .range(0.1..=3600.0)
            .unit_kind(UnitKind::Seconds)
            .tooltip(tlf!("Default target duration for role {role}", role = role))
            .automation_key("script.roleDuration")
            .show(ui);
        if let Some(seconds) = role_out.edit.events.landed().copied().flatten() {
            let seconds = seconds.clamp(0.1, 3600.0);
            let mut roles = serde_json::Map::new();
            roles.insert(role.to_owned(), json!(seconds));
            actions.push(Action::Command("script.setPacing", json!({"item": app.ui.script.item, "roleSeconds": roles})));
        }
    }

    Text::new(tlf!("Estimated runtime {seconds} s", seconds = format!("{:.1}", doc.total_seconds()))).automation_key("script.runtime").show(ui);
    let target_all = app.ui.script.target_sequence == Some(ALL_SEQUENCES);
    let has_sequence = !target_all && (target_sequence_id(app).is_some() || app.session.state.active_sequence.is_some());
    let can_sync = target_all || has_sequence;
    let create_hint = if target_all { tl!("Choose Active sequence or one sequence to create outputs") } else { tl!("Open a timeline sequence first") };
    let markers = Button::new(tl!("Create markers"))
        .tooltip(if has_sequence {
            tl!("Create or update one timeline marker per non-empty script line at its target timing; manual markers stay")
        } else {
            create_hint
        })
        .enabled(has_sequence)
        .automation_key("script.createMarkers")
        .show(ui);
    if markers.clicked() {
        actions.push(Action::Command("script.createMarkers", output_params(app, app.ui.script.item, false)));
    }
    let captions = Button::new(tl!("Create captions"))
        .tooltip(if has_sequence { tl!("Create one caption per non-empty line on the Script Captions track, timed by the line targets") } else { create_hint })
        .enabled(has_sequence)
        .automation_key("script.createCaptions")
        .show(ui);
    if captions.clicked() {
        actions.push(Action::Command("script.createCaptions", output_params(app, app.ui.script.item, false)));
    }
    let clips = Button::new(tl!("Create text clips"))
        .tooltip(if has_sequence { tl!("Create a text graphic clip per non-empty line at its target timing") } else { create_hint })
        .enabled(has_sequence)
        .automation_key("script.createClips")
        .show(ui);
    if clips.clicked() {
        actions.push(Action::Command("script.createClips", output_params(app, app.ui.script.item, false)));
    }
    let has_linked = doc.lines.iter().any(|line| line.media.is_some());
    let insert = Button::new(tl!("Insert linked media"))
        .tooltip(if has_sequence {
            tl!("Insert the linked media of each script line on the B-roll track at its target timing; creates the B-roll track if needed")
        } else {
            create_hint
        })
        .enabled(has_sequence && has_linked)
        .automation_key("script.insertMedia")
        .show(ui);
    if insert.clicked() {
        actions.push(Action::Command("script.insertMedia", output_params(app, app.ui.script.item, false)));
    }
    let has_broll = sequence_has_linked_broll(app, app.ui.script.item);
    let sync_media = Button::new(tl!("Sync linked media"))
        .tooltip(if has_sequence {
            tl!("Retime, add and remove linked B-roll clips to match the script pacing; manual edits are replaced by default")
        } else {
            create_hint
        })
        .enabled(has_sequence && has_broll)
        .automation_key("script.syncMedia")
        .show(ui);
    if sync_media.clicked() {
        actions.push(Action::Command("script.syncMedia", output_params(app, app.ui.script.item, false)));
    }
    let sync = Button::new(tl!("Sync generated"))
        .tooltip(if can_sync {
            tl!("Preview and update markers, captions and text clips generated from this script; edited outputs need a choice")
        } else {
            tl!("Open a timeline sequence first")
        })
        .enabled(can_sync)
        .automation_key("script.syncGenerated")
        .show(ui);
    if sync.clicked() {
        actions.push(Action::PreviewSync(output_params(app, app.ui.script.item, true)));
    }

    // The generated-output badge from the engine's status command.
    if can_sync && let Ok(status) = app.session.execute("script.generatedStatus", output_params(app, app.ui.script.item, true)) {
        let label = match status["status"].as_str() {
            Some("upToDate") => tl!("Generated outputs up to date"),
            Some("stale") => tl!("Generated outputs need syncing"),
            Some("conflict") => tl!("Generated outputs have manual edits"),
            _ => tl!("No generated outputs yet"),
        };
        Text::new(label).automation_key("script.generatedStatus").show(ui);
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
fn settings(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: Option<&ScriptDocument>) {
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
    let pacing = doc.filter(|doc| doc.mode == ScriptMode::SocialMedia).and_then(|doc| app.ui.script.item.map(|item| (item, doc.default_duration_seconds)));
    let default_seconds = Some(pacing.map_or(5.0, |(_, seconds)| seconds));
    let mut pacing_set = None;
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
            if let Some((item, _)) = pacing {
                Field::new(tl!("Default line duration")).show(ui, |ui, _| {
                    let out = NumberField::new(tl!("Default line duration"), Bind::given(default_seconds))
                        .range(0.1..=3600.0)
                        .unit_kind(UnitKind::Seconds)
                        .automation_key("script.settings.defaultDuration")
                        .show(ui);
                    if let Some(seconds) = out.edit.events.landed().copied().flatten() {
                        let seconds = seconds.clamp(0.1, 3600.0);
                        pacing_set = Some(json!({"item": item, "defaultSeconds": seconds}));
                    }
                });
            }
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
    if let Some(params) = pacing_set {
        super::command(app, "script.setPacing", params);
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
