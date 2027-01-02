//! Search and selection are view state; mutations dispatch atomic owner-scoped commands.
use super::labels;
use super::marker_properties::Owner;
use crate::FilmcraftApp;
use craft::behavior::{DisplayOrder, ItemSource, Selection, SelectionChange};
use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::choice::{Segmented, Swatch};
use craft::ui::contract::overlay::Anchor;
use craft::ui::contract::{Bind, CollectionEvent, Entry, Props as _, Show as _, ShowCollection as _, ShowContainer as _, Trigger};
use craft::ui::display::Text;
use craft::ui::list::{List, ListRow, StripeLook};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::notices::{Notice, NoticeLayout};
use craft::ui::primitives::StrokeWidth;
use craft::ui::style::DataColor;
use craft::ui::style::TypeRole;
use craft::ui::text::TextField;
use egui::{Color32, Rect};
use filmcraft_project::{Label, Marker};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::borrow::Cow;

/// The Markers panel's view state: the saved scope and search, and the selection of the shown owner.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub source: bool,
    pub search: String,
    #[serde(skip)]
    pub owner: Option<Owner>,
    #[serde(skip)]
    pub selection: Selection<u64>,
    #[serde(skip)]
    pub project: Option<std::sync::Arc<()>>,
    /// The marker whose context menu the list asked for and where it opens; the menu draws while it is open.
    #[serde(skip)]
    pub menu: Option<(u64, egui::Pos2)>,
}

/// The shown markers as the list's item source.
struct Rows<'a> {
    shown: &'a [&'a Marker],
}

impl DisplayOrder<u64> for Rows<'_> {
    fn len(&self) -> usize {
        self.shown.len()
    }

    fn key(&self, at: usize) -> u64 {
        self.shown[at].id.0
    }

    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        Some(Cow::Borrowed(self.shown[at].name.as_str()))
    }
}

impl ItemSource<u64> for Rows<'_> {}

fn seek(app: &mut FilmcraftApp, source: bool, start: filmcraft_time::Tick) {
    if source {
        if let Err(e) = app.session.execute("source.setPlayhead", json!({"time":start.0})) {
            app.ui.status = e.to_string();
        }
    } else {
        app.session.set_playhead(start);
    }
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    use craft::ui::contract::Pad;
    use craft::ui::layout_components::Stack;

    // The panel's content keeps the panel padding from its edges, as production's did.
    Stack::new().fill().pad(Pad::Regular).show_at(ui, rect, |ui, _| panel_body(app, ui));
}

fn panel_body(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let mut state = std::mem::take(&mut app.ui.markers_panel);
    let ctx = ui.ctx().clone();
    ui.horizontal_wrapped(|ui| {
        let entries = [Entry::new(false, tl!("Sequence")).key("Sequence"), Entry::new(true, tl!("Source")).key("Source")];
        Segmented::new(tl!("Scope"), Bind::bound(&mut state.source), &entries).automation_key("markers.scope").show(ui);
        if Button::new(tl!("Manage Colors…")).automation_key("markers.manageColors").show(ui).clicks > 0 {
            super::palette_manager::open(app, &ctx);
        }
    });
    // a row's gap above and below the search field, so it does not crowd the scope buttons or the title
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.tokens().space.gap.row;
    ui.add_space(gap);
    TextField::search(tl!("Search markers"), Bind::bound(&mut state.search))
        .placeholder(tl!("Search name, notes, author"))
        .sizing(craft::ui::contract::Sizing::FillWidth)
        .automation_key("markers.search")
        .show(ui);
    ui.add_space(gap);
    let owner = Owner::current(app, state.source);
    if owner != state.owner || state.project.as_ref().is_none_or(|p| !std::sync::Arc::ptr_eq(p, &app.session.project_instance)) {
        state.selection = Selection::default();
        state.menu = None;
        state.owner = owner;
        state.project = Some(app.session.project_instance.clone());
    }
    let Some((owner, (title, rate, drop, markers))) = owner.and_then(|owner| owner.details(app).map(|d| (owner, d))) else {
        Text::new(if state.source { tl!("No source clip open") } else { tl!("No sequence open") }).role(TypeRole::Label).show(ui);
        app.ui.markers_panel = state;
        return;
    };
    Text::new(title).role(TypeRole::Label).show(ui);
    let hidden = app.session.state.hidden_marker_colors.clone();
    let hidden_custom = app.session.state.hidden_custom_marker_colors.clone();
    let mut customs = super::custom_colors::available(app);
    for c in markers.iter().filter_map(|m| m.custom_color) {
        if !customs.contains(&c) && customs.len() < 64 {
            customs.push(c);
        }
    }
    // One chip per label, then one per custom colour: the key part, the name, the colour, whether shown, the command's colour.
    let mut chips = Vec::new();
    for color in Label::ALL {
        chips.push((
            color.name().to_string(),
            crate::i18n::I18N.t(crate::i18n::lang(), color.name()).to_string(),
            labels::rgba(&app.session.prefs.labels, color, None),
            !hidden.contains(&color),
            json!(color.name()),
        ));
    }
    for color in customs {
        let rgba = labels::rgba(&app.session.prefs.labels, Label::ALL[0], Some(color));
        chips.push((color.hex(), super::custom_colors::name(app, color), rgba, !hidden_custom.contains(&color), json!(color)));
    }
    ui.horizontal_wrapped(|ui| {
        for (key, name, rgba, on, command_color) in chips {
            // Small cells, as production's filter row of small colour chips in one line.
            let out = Swatch::new(name.clone(), rgba).cell().toggled(Some(on)).tooltip(name).automation_key(format!("markers.filter.{key}")).show(ui);
            if let Some(visible) = out.toggled
                && let Err(e) = app.session.execute("markers.filterColors", json!({"color":command_color,"visible":visible}))
            {
                app.ui.status = e.to_string();
            }
        }
    });
    let query = state.search.to_lowercase();
    let shown: Vec<&Marker> = markers
        .iter()
        .filter(|m| {
            m.custom_color.map_or(!hidden.contains(&m.color), |c| !hidden_custom.contains(&c))
                && (query.is_empty() || [&m.name, &m.comment, &m.author].iter().any(|s| s.to_lowercase().contains(&query)))
        })
        .collect();
    // Hidden rows are never accidental bulk-operation targets.
    let visible_ids: std::collections::BTreeSet<u64> = shown.iter().map(|m| m.id.0).collect();
    state.selection.items.retain(|id| visible_ids.contains(id));
    if state.selection.lead.is_some_and(|k| !visible_ids.contains(&k)) {
        state.selection.lead = None;
    }
    if state.selection.anchor.is_some_and(|k| !visible_ids.contains(&k)) {
        state.selection.anchor = None;
    }
    let selected: std::collections::BTreeSet<u64> = state.selection.items.iter().copied().collect();
    let bulk_colors: Vec<(String, String)> = Label::ALL
        .iter()
        .map(|p| (p.name().to_string(), crate::i18n::I18N.t(crate::i18n::lang(), p.name()).to_string()))
        .chain(super::custom_colors::available(app).into_iter().map(|c| (c.hex(), super::custom_colors::name(app, c))))
        .collect();
    let mut bulk_pick = None;
    ui.horizontal_wrapped(|ui| {
        if Button::new(tl!("Select all")).tooltip(tl!("Select all visible markers")).automation_key("markers.selectAll").show(ui).clicks > 0 {
            let ids: Vec<u64> = shown.iter().map(|m| m.id.0).collect();
            state.selection = Selection::new(ids.clone(), ids.last().copied(), ids.first().copied());
        }
        let delete =
            Button::new(tl!("Delete")).tooltip(tl!("Delete selected markers")).enabled(!selected.is_empty()).automation_key("markers.deleteSelected").show(ui);
        if delete.clicks > 0 {
            bulk(app, owner, &selected, "markers.delete", None);
        }
        let color = Button::new(tl!("Color")).tooltip(tl!("Color selected markers")).enabled(!selected.is_empty()).automation_key("markers.bulkColor").show(ui);
        Menu::new(tl!("Color selected markers")).opened_by(&color.response, Trigger::Click).show(ui, |ui, _| {
            for (key, name) in &bulk_colors {
                if MenuItem::new(name.clone()).automation_key(format!("markers.bulkColor.{key}")).show(ui).ran {
                    bulk_pick = Some(key.clone());
                }
            }
        });
        Text::new(tlf!("{count} selected", count = selected.len())).role(TypeRole::Label).show(ui);
    });
    if let Some(color) = bulk_pick {
        bulk(app, owner, &selected, "markers.edit", Some(&color));
    }
    if shown.is_empty() {
        let text = if markers.is_empty() { tl!("No markers") } else { tl!("No matching markers") };
        // At the start under the buttons, as production's list wrote it, not the centred empty state of a whole panel.
        Notice::new(Tone::Neutral, text).layout(NoticeLayout::Inline).show(ui);
        app.ui.markers_panel = state;
        return;
    }
    let source = Rows { shown: &shown };
    let label_prefs = &app.session.prefs.labels;
    let display = super::time_display::current(app);
    let time = |tick| filmcraft_time::format_time(tick, rate, drop, display, 48000);
    let out =
        List::<u64>::new(tl!("Markers")).selection(Bind::bound(&mut state.selection)).automation_key("markers.list").show_items(ui, &source, &mut |_, icx| {
            let m = shown[icx.at];
            let name = if m.name.is_empty() { tl!("Marker") } else { &m.name };
            let mut line = time(m.start);
            if m.duration > filmcraft_time::Tick::ZERO {
                line.push_str(&format!("  ({})", time(m.duration)));
            }
            if m.kind == filmcraft_project::MarkerKind::Chapter {
                line.push_str("  ");
                line.push_str(tl!("Chapter"));
            }
            if !m.author.is_empty() {
                line.push_str(&format!("  · {}", m.author));
            }
            let row = ListRow::new(name.to_string())
                .stripe(DataColor::new(Color32::from(labels::rgba(label_prefs, m.color, m.custom_color))), StrokeWidth::Heavy)
                // An inset rounded bar in the marker's colour, the name and time past it, as production's list drew it.
                .stripe_look(StripeLook::Bar)
                .detail(line)
                // The time reads as a timecode: the accent ink with even digits, as production's list wrote it.
                .detail_tone(Tone::Accent)
                .detail_tabular()
                .automation_key(format!("markers.row.{}", m.id.0));
            // The author and the notes, when the marker has either: an empty tip would show as a blank box.
            let tip = [m.author.as_str(), m.comment.as_str()].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n");
            if tip.is_empty() { row } else { row.tooltip(tip) }
        });
    let response = out.response.clone();
    for event in super::without_key_moves(&ctx, &out.shown, out.events) {
        match event {
            CollectionEvent::Selection { change, .. } => {
                let key = match &change {
                    SelectionChange::Set(keys) => keys.last().copied(),
                    SelectionChange::Toggle(key) => Some(*key),
                    _ => None,
                };
                if let Some(m) = key.and_then(|k| shown.iter().find(|m| m.id.0 == k)) {
                    seek(app, state.source, m.start);
                }
            }
            CollectionEvent::Picked { key, .. } => {
                if let Some(m) = shown.iter().find(|m| m.id.0 == key) {
                    seek(app, state.source, m.start);
                }
            }
            CollectionEvent::Activate(key) => {
                if let Some(m) = shown.iter().find(|m| m.id.0 == key) {
                    super::marker_properties::open_owned(app, &ctx, m, owner);
                }
            }
            CollectionEvent::ContextMenu(request) => state.menu = Some((request.key, request.at)),
            _ => {}
        }
    }
    if let Some((key, at)) = state.menu {
        if let Some(m) = markers.iter().find(|m| m.id.0 == key) {
            let nodes = super::marker_menu::owned_nodes(app, m, owner, "markers.menu");
            let mut open = true;
            let shown = Menu::context(tl!("Marker menu"), &response)
                .anchor(Anchor::Point(at))
                .open(Bind::bound(&mut open))
                .show(ui, |ui, _| craft::menu::context::rows(ui, &nodes));
            if shown.output.closed.is_some() {
                open = false;
            }
            if !open {
                state.menu = None;
            }
        } else {
            state.menu = None;
        }
    }
    app.ui.markers_panel = state;
}

fn bulk(app: &mut FilmcraftApp, owner: Owner, ids: &std::collections::BTreeSet<u64>, command: &str, color: Option<&str>) {
    let mut p = owner.params();
    p["markers"] = json!(ids);
    if let Some(color) = color {
        p["color"] = json!(color);
    }
    if let Err(e) = app.session.execute(command, p) {
        app.ui.status = e.to_string();
    }
}
