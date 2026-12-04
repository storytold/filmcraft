//! Search and selection are view state; mutations dispatch atomic owner-scoped commands.
use super::marker_properties::{Owner, marker_preset_rgb, marker_rgb};
use crate::FilmcraftApp;
use crate::state::SelectedMarker;
use egui::{Color32, Rect, Sense, vec2};
use filmcraft_project::{Label, Marker, TrackKind};
use filmcraft_time::{FrameRate, Tick};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    #[default]
    All,
    Sequence,
    Clip,
    Source,
}

impl Scope {
    const ALL: [(Self, &'static str); 4] = [(Self::All, "All"), (Self::Sequence, "Sequence"), (Self::Clip, "Clip"), (Self::Source, "Source")];
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub scope: Scope,
    pub search: String,
    #[serde(skip)]
    pub scope_key: Option<(Scope, Option<u64>)>,
    #[serde(skip)]
    pub selected: BTreeSet<u64>,
    #[serde(skip)]
    pub anchor: Option<u64>,
    #[serde(skip)]
    pub project: Option<std::sync::Arc<()>>,
}

struct Entry {
    owner: Owner,
    marker: Marker,
    timeline_time: Tick,
    badge: String,
}

struct Listing {
    title: String,
    rate: FrameRate,
    drop: bool,
    empty_hint: &'static str,
    entries: Vec<Entry>,
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let mut state = std::mem::take(&mut app.ui.markers_panel);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(6.0)));
    let ui = &mut child;
    draw_scope_bar(app, ui, &mut state);
    let response = ui.add(egui::TextEdit::singleline(&mut state.search).hint_text(tl!("Search name, notes, author")).desired_width(f32::INFINITY));
    app.auto.add_response("markers.search", &response, tl!("Search markers"));

    let cur_key = (
        state.scope,
        if state.scope == Scope::Source { app.session.state.source_item.map(|id| id.0) } else { app.session.state.active_sequence.map(|id| id.0) },
    );
    if state.scope_key != Some(cur_key) || state.project.as_ref().is_none_or(|p| !std::sync::Arc::ptr_eq(p, &app.session.project_instance)) {
        state.selected.clear();
        state.anchor = None;
        state.scope_key = Some(cur_key);
        state.project = Some(app.session.project_instance.clone());
    }
    let Some(listing) = collect_entries(app, state.scope) else {
        ui.label(if state.scope == Scope::Source { tl!("No source clip open") } else { tl!("No sequence open") });
        app.ui.markers_panel = state;
        return;
    };
    ui.label(&listing.title);
    draw_filter_bar(app, ui, &listing.entries);

    let hidden = app.session.state.hidden_marker_colors.clone();
    let hidden_custom = app.session.state.hidden_custom_marker_colors.clone();
    let query = state.search.to_lowercase();
    let shown: Vec<&Entry> = listing
        .entries
        .iter()
        .filter(|e| {
            let m = &e.marker;
            m.custom_color.map_or(!hidden.contains(&m.color), |c| !hidden_custom.contains(&c))
                && (query.is_empty() || [&m.name, &m.comment, &m.author, &e.badge].iter().any(|s| s.to_lowercase().contains(&query)))
        })
        .collect();
    // Hidden rows are never accidental bulk-operation targets.
    let visible_ids: BTreeSet<_> = shown.iter().map(|e| e.marker.id.0).collect();
    state.selected.retain(|id| visible_ids.contains(id));

    draw_action_bar(app, ui, &mut state, &shown);

    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        if shown.is_empty() {
            ui.label(if listing.entries.is_empty() { crate::i18n::t(listing.empty_hint) } else { tl!("No matching markers") });
        }
        for (index, entry) in shown.iter().enumerate() {
            draw_marker_row(app, ui, &mut state, &shown, index, entry, listing.rate, listing.drop);
        }
    });
    app.ui.markers_panel = state;
}

fn draw_scope_bar(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State) {
    ui.horizontal_wrapped(|ui| {
        for (scope, label) in Scope::ALL {
            let response = ui.selectable_label(state.scope == scope, crate::i18n::t(label));
            app.auto.add_response(&format!("markers.scope.{label}"), &response, crate::i18n::t(label));
            if response.clicked() {
                state.scope = scope;
            }
        }
        let response = ui.button(tl!("Manage Colors…"));
        app.auto.add_response("markers.manageColors", &response, tl!("Manage Colors"));
        if response.clicked() {
            super::palette_manager::open(app);
        }
    });
}

fn collect_entries(app: &FilmcraftApp, scope: Scope) -> Option<Listing> {
    if scope == Scope::Source {
        let owner = Owner::current(app, true)?;
        let (title, rate, drop, markers) = owner.details(app)?;
        let mut entries: Vec<Entry> = markers.into_iter().map(|m| Entry { owner, timeline_time: m.start, marker: m, badge: String::new() }).collect();
        entries.sort_by_key(|e| (e.timeline_time, e.marker.id.0));
        return Some(Listing { title, rate, drop, empty_hint: "No markers", entries });
    }
    let seq_id = app.session.state.active_sequence?;
    let item = app.session.project.item(seq_id)?;
    let seq = app.session.project.sequence(seq_id)?;
    let (rate, drop) = (seq.settings.frame_rate, seq.settings.drop_frame);
    let mut entries = Vec::new();
    let seq_owner = Owner::Sequence(seq_id.0);
    if matches!(scope, Scope::All | Scope::Sequence) {
        let badge = if scope == Scope::All { "SEQ".to_string() } else { String::new() };
        for m in &seq.markers {
            entries.push(Entry { owner: seq_owner, timeline_time: m.start, marker: m.clone(), badge: badge.clone() });
        }
    }
    let mut selected_clip_count = 0usize;
    if matches!(scope, Scope::All | Scope::Clip) {
        let sel = &app.session.state.selection;
        for (tracks, prefix) in [(&seq.video_tracks, "V"), (&seq.audio_tracks, "A")] {
            for (ti, tr) in tracks.iter().enumerate() {
                let track_tag = format!("{prefix}{}", ti + 1);
                for it in &tr.items {
                    if scope == Scope::Clip && !sel.contains(&it.id) {
                        continue;
                    }
                    if scope == Scope::Clip {
                        selected_clip_count += 1;
                    }
                    let owner = Owner::Clip { sequence: seq_id.0, clip: it.id.0 };
                    let badge = format!("{track_tag} · {}", it.name);
                    for m in &it.markers {
                        let Some((t0, _)) = it.marker_timeline_range(m.start, m.duration) else { continue };
                        entries.push(Entry { owner, timeline_time: t0, marker: m.clone(), badge: badge.clone() });
                    }
                }
            }
        }
        let _ = TrackKind::Video;
    }
    entries.sort_by_key(|e| (e.timeline_time, e.marker.id.0));
    let (title, empty_hint) = match scope {
        Scope::All => (tlf!("Sequence: {name}", name = &item.name), "No markers"),
        Scope::Sequence => (tlf!("Sequence: {name}", name = &item.name), "No markers"),
        Scope::Clip if selected_clip_count == 0 => (tl!("Selected Clip").to_string(), "Select a clip on the Timeline"),
        Scope::Clip => (tl!("Selected Clip").to_string(), "No markers"),
        Scope::Source => return None,
    };
    Some(Listing { title, rate, drop, empty_hint, entries })
}

fn draw_filter_bar(app: &mut FilmcraftApp, ui: &mut egui::Ui, entries: &[Entry]) {
    let hidden = app.session.state.hidden_marker_colors.clone();
    let hidden_custom = app.session.state.hidden_custom_marker_colors.clone();
    let mut customs = super::custom_colors::available(app);
    for c in entries.iter().filter_map(|e| e.marker.custom_color) {
        if !customs.contains(&c) && customs.len() < 64 {
            customs.push(c);
        }
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(tl!("Filter")).small().color(app.tokens.text_dim));
        for color in Label::MARKER_PALETTE {
            let on = !hidden.contains(&color);
            let response = filter(ui, marker_preset_rgb(app, color), on).on_hover_text(crate::i18n::t(color.name()));
            app.auto.add_response(&format!("markers.filter.{}", color.name()), &response, crate::i18n::t(color.name()));
            if response.clicked()
                && let Err(e) = app.session.execute("markers.filterColors", json!({"color": color.name(), "visible": !on}))
            {
                app.ui.status = e.to_string();
            }
        }
    });
    if !customs.is_empty() {
        ui.horizontal_wrapped(|ui| {
            for color in customs {
                let on = !hidden_custom.contains(&color);
                let response = filter(ui, color.0, on).on_hover_text(super::custom_colors::name(app, color));
                app.auto.add_response(&format!("markers.filter.{}", color.hex()), &response, &color.hex());
                if response.clicked()
                    && let Err(e) = app.session.execute("markers.filterColors", json!({"color": color, "visible": !on}))
                {
                    app.ui.status = e.to_string();
                }
            }
        });
    }
}

fn draw_action_bar(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State, shown: &[&Entry]) {
    ui.horizontal_wrapped(|ui| {
        let r = ui.button(tl!("Select all"));
        app.auto.add_response("markers.selectAll", &r, tl!("Select all visible markers"));
        if r.clicked() {
            state.selected = shown.iter().map(|e| e.marker.id.0).collect();
        }
        let r = ui.add_enabled(!state.selected.is_empty(), egui::Button::new(tl!("Delete")));
        app.auto.add_response("markers.deleteSelected", &r, tl!("Delete selected markers"));
        if r.clicked() {
            bulk_entries(app, shown, &state.selected, "markers.delete", None);
        }
        ui.add_enabled_ui(!state.selected.is_empty(), |ui| {
            let menu = ui.menu_button(tl!("Color"), |ui| {
                for preset in Label::MARKER_PALETTE {
                    let name = crate::i18n::t(preset.name());
                    let r = color_menu_row(ui, marker_preset_rgb(app, preset), name);
                    app.auto.add_response(&format!("markers.bulkColor.{}", preset.name()), &r, name);
                    if r.clicked() {
                        bulk_entries(app, shown, &state.selected, "markers.edit", Some(preset.name()));
                        ui.close();
                    }
                }
                for color in super::custom_colors::available(app) {
                    let name = super::custom_colors::name(app, color);
                    let r = color_menu_row(ui, color.0, &name);
                    app.auto.add_response(&format!("markers.bulkColor.{}", color.hex()), &r, &color.hex());
                    if r.clicked() {
                        bulk_entries(app, shown, &state.selected, "markers.edit", Some(&color.hex()));
                        ui.close();
                    }
                }
            });
            app.auto.add_response("markers.bulkColor", &menu.response, tl!("Color selected markers"));
        });
        draw_default_color_picker(app, ui);
        ui.label(tlf!("{count} selected", count = state.selected.len()));
    });
}

fn draw_default_color_picker(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let (def_preset, def_custom) = app.session.default_marker_color();
    let [dr, dg, db] = def_custom.map_or_else(|| marker_preset_rgb(app, def_preset), |c| c.0);
    let menu = ui.menu_button(tl!("Default"), |ui| {
        for preset in Label::MARKER_PALETTE {
            let name = crate::i18n::t(preset.name());
            let r = color_menu_row(ui, marker_preset_rgb(app, preset), name);
            app.auto.add_response(&format!("markers.defaultColor.{}", preset.name()), &r, name);
            if r.clicked() {
                if let Err(e) = app.session.execute("markers.setDefaultColor", json!({"color": preset.name()})) {
                    app.ui.status = e.to_string();
                }
                ui.close();
            }
        }
        for color in super::custom_colors::available(app) {
            let name = super::custom_colors::name(app, color);
            let r = color_menu_row(ui, color.0, &name);
            app.auto.add_response(&format!("markers.defaultColor.{}", color.hex()), &r, &color.hex());
            if r.clicked() {
                if let Err(e) = app.session.execute("markers.setDefaultColor", json!({"color": color.hex()})) {
                    app.ui.status = e.to_string();
                }
                ui.close();
            }
        }
    });
    let dot = Rect::from_min_size(egui::pos2(menu.response.rect.max.x + 2.0, menu.response.rect.center().y - 5.0), vec2(10.0, 10.0));
    ui.painter().rect_filled(dot, 2.0, Color32::from_rgb(dr, dg, db));
    ui.painter().rect_stroke(dot, 2.0, egui::Stroke::new(1.0, Color32::from_white_alpha(170)), egui::StrokeKind::Inside);
    ui.add_space(12.0);
    app.auto.add_response("markers.defaultColor", &menu.response, tl!("Default marker color"));
}

fn color_menu_row(ui: &mut egui::Ui, rgb: [u8; 3], label: &str) -> egui::Response {
    ui.horizontal(|ui| {
        let (rect, swatch) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::click());
        ui.painter().rect_filled(rect, 2.0, Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
        ui.painter().rect_stroke(rect, 2.0, egui::Stroke::new(1.0, Color32::from_white_alpha(150)), egui::StrokeKind::Inside);
        swatch.union(ui.button(label))
    })
    .inner
}

#[allow(clippy::too_many_arguments)]
fn draw_marker_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State, shown: &[&Entry], index: usize, entry: &Entry, rate: FrameRate, drop: bool) {
    let m = &entry.marker;
    let selected = state.selected.contains(&m.id.0);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
    let t = app.tokens;
    if selected || response.hovered() {
        ui.painter().rect_filled(rect, 3.0, if selected { t.row_selected } else { t.hover });
    }
    let [r, g, b] = marker_rgb(app, m);
    ui.painter().rect_filled(Rect::from_min_size(rect.min + vec2(4.0, 6.0), vec2(4.0, 30.0)), 2.0, Color32::from_rgb(r, g, b));
    let name = if m.name.is_empty() { tl!("Marker") } else { &m.name };
    let heading = if entry.badge.is_empty() { name.to_string() } else { format!("{name}  [{}]", entry.badge) };
    let time = |tick| filmcraft_time::format_time(tick, rate, drop, filmcraft_time::TimeDisplay::Timecode, 48000);
    let mut line = time(entry.timeline_time);
    if m.duration > Tick::ZERO {
        line.push_str(&format!("  ({})", time(m.duration)));
    }
    if m.kind == filmcraft_project::MarkerKind::Chapter {
        line.push_str("  ");
        line.push_str(tl!("Chapter"));
    }
    if !m.author.is_empty() {
        line.push_str(&format!("  · {}", m.author));
    }
    ui.painter().text(rect.min + vec2(16.0, 12.0), egui::Align2::LEFT_CENTER, &heading, crate::theme::Tokens::ui(12.0), t.text);
    ui.painter().text(rect.min + vec2(16.0, 29.0), egui::Align2::LEFT_CENTER, line, crate::theme::Tokens::mono(11.0), t.hot_text);
    app.auto.add_response(&format!("markers.row.{}", m.id.0), &response, name);
    if response.clicked() {
        let mods = ui.input(|i| i.modifiers);
        if mods.shift
            && let Some(anchor) = state.anchor.and_then(|id| shown.iter().position(|e| e.marker.id.0 == id))
        {
            if !mods.command {
                state.selected.clear();
            }
            for e in shown.iter().take(index.max(anchor) + 1).skip(index.min(anchor)) {
                state.selected.insert(e.marker.id.0);
            }
        } else if mods.command {
            if selected {
                state.selected.retain(|id| *id != m.id.0);
            } else {
                state.selected.insert(m.id.0);
            }
            state.anchor = Some(m.id.0);
        } else {
            state.selected = BTreeSet::from([m.id.0]);
            state.anchor = Some(m.id.0);
        }
        match entry.owner {
            Owner::Source(_) => {
                if let Err(e) = app.session.execute("source.setPlayhead", json!({"time": m.start.0})) {
                    app.ui.status = e.to_string();
                }
            }
            Owner::Sequence(_) => {
                app.ui.selected_marker = Some(SelectedMarker::Sequence(m.id.0));
                app.session.set_playhead(entry.timeline_time);
            }
            Owner::Clip { clip, .. } => {
                app.ui.selected_marker = Some(SelectedMarker::Clip { clip, marker: m.id.0 });
                app.session.set_playhead(entry.timeline_time);
            }
        }
    }
    if response.double_clicked() && ui.input(|i| !i.modifiers.command && !i.modifiers.shift) {
        super::marker_properties::open_owned(app, m, entry.owner);
    }
    response.clone().on_hover_text(format!("{}\n{}", m.author, m.comment));
    response.context_menu(|ui| super::misc::marker_owned_menu(app, ui, m, "markers.menu", entry.owner));
}

fn bulk_entries(app: &mut FilmcraftApp, shown: &[&Entry], selected: &BTreeSet<u64>, command: &str, color: Option<&str>) {
    let mut by_owner: Vec<(Owner, BTreeSet<u64>)> = Vec::new();
    for e in shown {
        if !selected.contains(&e.marker.id.0) {
            continue;
        }
        if let Some((_, ids)) = by_owner.iter_mut().find(|(o, _)| *o == e.owner) {
            ids.insert(e.marker.id.0);
        } else {
            by_owner.push((e.owner, BTreeSet::from([e.marker.id.0])));
        }
    }
    for (owner, ids) in by_owner {
        let mut p = owner.params();
        p["markers"] = json!(ids);
        if let Some(color) = color {
            p["color"] = json!(color);
            p["setDefault"] = json!(true);
        }
        if let Err(e) = app.session.execute(command, p) {
            app.ui.status = e.to_string();
        }
    }
}

fn filter(ui: &mut egui::Ui, rgb: [u8; 3], on: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
    let [r, g, b] = rgb;
    let color = Color32::from_rgb(r, g, b);
    if on {
        ui.painter().rect_filled(rect.shrink(2.0), 3.0, color);
        ui.painter().rect_stroke(rect.shrink(2.0), 3.0, egui::Stroke::new(0.8, Color32::from_white_alpha(120)), egui::StrokeKind::Inside);
    } else {
        ui.painter().rect_stroke(rect.shrink(2.5), 3.0, egui::Stroke::new(1.2, color), egui::StrokeKind::Inside);
    }
    response
}
