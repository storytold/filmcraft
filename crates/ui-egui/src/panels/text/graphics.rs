//! Search and edit the text layers in the active sequence.

use std::cell::RefCell;
use std::rc::Rc;

use craft::behavior::{Selection, SelectionChange, keyed};
use craft::ui::bars::{Bar, BarKind};
use craft::ui::contract::{Bind, CollectionEvent, Pad, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::Stack;
use craft::ui::list::{LeadColumn, List, ListRow, RowEvent};
use craft::ui::style::SurfaceKind;
use craft::ui::text::{FieldLook, TextField};
use filmcraft_project::ClipId;
use filmcraft_time::{Tick, format_time};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::PanelKind;

/// A text layer of a graphic clip in the active sequence.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct GraphicText {
    /// The clip containing the layer.
    pub clip: ClipId,
    /// The layer's index within the graphic.
    pub layer: usize,
    /// The clip's timeline start.
    pub start: Tick,
    /// The video track label.
    pub track: String,
    /// The layer's optional name.
    pub name: Option<String>,
    /// The sampled text.
    pub text: String,
    /// The timeline position at which the text was sampled.
    pub at: Tick,
}

/// Text layers in timeline order, sampled at the playhead or their clip's start.
pub(super) fn graphic_texts(seq: &filmcraft_project::Sequence, at: Tick) -> Vec<GraphicText> {
    use filmcraft_project::graphic::{TEXT_LAYER, layer_indices};
    let mut out = Vec::new();
    for (ti, track) in seq.video_tracks.iter().enumerate() {
        for it in &track.items {
            let t = if it.start <= at && at < it.end() { at } else { it.start };
            let mt = it.effect_time_at(t);
            for (layer, ei) in layer_indices(&it.effects).into_iter().enumerate() {
                let Some(e) = it.effects.get(ei).filter(|e| e.effect == TEXT_LAYER) else { continue };
                let text = match e.param("text").map(|p| p.value_at(mt)) {
                    Some(filmcraft_project::ParamValue::Text(s)) => s,
                    _ => String::new(),
                };
                let name = match e.param("name").map(|p| p.value.clone()) {
                    Some(filmcraft_project::ParamValue::Text(n)) if !n.trim().is_empty() => Some(n),
                    _ => None,
                };
                out.push((ti, GraphicText { clip: it.id, layer, start: it.start, track: format!("V{}", ti + 1), name, text, at: t }));
            }
        }
    }
    out.sort_by(|(ta, a), (tb, b)| a.start.cmp(&b.start).then(ta.cmp(tb)).then(a.layer.cmp(&b.layer)));
    out.into_iter().map(|(_, g)| g).collect()
}

fn select(actions: &mut Vec<(String, Value)>, clip: ClipId, layer: usize) {
    actions.push(("timeline.select".into(), json!({"clips": [clip.0]})));
    actions.push(("graphics.selectLayer".into(), json!({"clip": clip.0, "layers": [layer]})));
}

/// Shows the sequence's searchable graphic text layers.
pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: egui::Rect) {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("text-graphics"));
    let project = app.session.project.clone();
    let Some(seq) = app.session.state.active_sequence.and_then(|id| project.sequence(id)) else {
        Text::new(tl!("Open a sequence to search its graphics")).shade(Shade::Faint).show(&mut child);
        return;
    };
    let entries = graphic_texts(seq, app.session.playhead());
    let rate = seq.settings.frame_rate;
    let df = seq.settings.drop_frame;
    let display = seq.settings.display;
    let selected_clips = &app.session.state.selection;
    let selected_layers = &app.session.state.graphic_layers;
    let selected: Vec<_> =
        entries.iter().filter(|g| selected_clips.contains(&g.clip) && selected_layers.contains(&g.layer)).map(|g| (g.clip, g.layer)).collect();
    let selection = Selection::new(selected, None, None);
    let actions = Rc::new(RefCell::new(Vec::<(String, Value)>::new()));
    Stack::new().fill().show(&mut child, |ui, _| {
        Bar::new(tl!("Graphics"), BarKind::Tool).show(ui, |ui, _| {
            // Select Find Box focuses the shown tab's search field by the Text panel's find key.
            let mut search = TextField::search(tl!("Search graphics text"), Bind::bound(&mut app.ui.graphics_search))
                .placeholder(tl!("Search"))
                .automation_key("text.graphics.search");
            if let Some(key) = crate::panels::keyboard::find_key(PanelKind::Text) {
                search = search.doc_key(key);
            }
            search.show(ui);
        });
        let q = app.ui.graphics_search.to_lowercase();
        let filtered: Vec<_> = entries
            .iter()
            .filter(|g| q.is_empty() || g.text.to_lowercase().contains(&q) || g.name.as_deref().unwrap_or("").to_lowercase().contains(&q))
            .collect();
        let source = keyed(&filtered, |g| (g.clip, g.layer));
        // each row finds its entry by key, not by a scan of every entry
        let by_key: std::collections::HashMap<_, _> = filtered.iter().map(|g| ((g.clip, g.layer), *g)).collect();
        let empty = if entries.is_empty() { tl!("No text graphics in this sequence. Add text with the Type tool.") } else { tl!("No matching text.") };
        // The rows sit in a sunken well under the toolbar, as production set them apart from the panel (as the
        // Transcript tab's words do).
        let mut shown = None;
        Stack::new().fill().pad(Pad::Control).show(ui, |ui, _| {
            Stack::new().fill().surface(SurfaceKind::Sunken).pad(Pad::Control).show(ui, |ui, _| {
                shown = Some(
                    List::new(tl!("Graphic text")).select(SelectMode::Single).striped(true).empty(empty).selection(Bind::given(selection.clone())).show_items(
                        ui,
                        &source,
                        &mut |key, icx| {
                            let Some(g) = by_key.get(key).copied() else { return ListRow::spacer() };
                            let key_text = format!("text.graphics.{}.{}", g.clip.0, g.layer);
                            let label = g.name.as_ref().map_or_else(|| g.track.clone(), |name| format!("{} · {name}", g.track));
                            let time = format_time(g.start, rate, df, display, 48_000);
                            let field = TextField::new(tl!("Graphic text"), Bind::given(g.text.clone()))
                                .lines(1)
                                .max_lines(8)
                                .look(FieldLook::Inline)
                                .automation_key(format!("{key_text}.text"));
                            let actions = actions.clone();
                            let (clip, layer, at, old, selected) = (g.clip, g.layer, g.at, g.text.clone(), selection.contains(key));
                            ListRow::new(g.text.clone())
                                .automation_key(format!("{key_text}.row"))
                                .lead_key(format!("{key_text}.goto"))
                                .striped(icx.row.striped)
                                .lead_column(LeadColumn::new("00:00:00:00").time(time).text(label))
                                .label_field(field, move |out| {
                                    if out.response.gained_focus() && !selected {
                                        select(&mut actions.borrow_mut(), clip, layer);
                                    }
                                    if let Some(text) = out.events.committed().filter(|text| *text != &old) {
                                        actions
                                            .borrow_mut()
                                            .push(("graphics.set".into(), json!({"clip": clip.0, "layer": layer, "props": {"text": text}, "time": at.0})));
                                    }
                                })
                        },
                    ),
                );
            });
        });
        let Some(out) = shown else { return };
        // A lead click also moves the list selection: the click's own events select, so the selection events of that
        // pass are skipped (as the caption list does).
        let lead_clicked = out.events.iter().any(|event| matches!(event, CollectionEvent::Item(_, RowEvent::LeadClicked { .. })));
        for event in out.events {
            match event {
                CollectionEvent::Selection { .. } if lead_clicked => {}
                CollectionEvent::Item(key, RowEvent::LeadClicked { .. }) => {
                    if let Some(g) = entries.iter().find(|g| (g.clip, g.layer) == key) {
                        actions.borrow_mut().push(("playhead.set".into(), json!({"time": g.start.0})));
                        select(&mut actions.borrow_mut(), g.clip, g.layer);
                    }
                }
                CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } => {
                    if let Some((clip, layer)) = keys.last() {
                        select(&mut actions.borrow_mut(), *clip, *layer);
                    }
                }
                CollectionEvent::Selection { change: SelectionChange::Toggle((clip, layer)), .. } => select(&mut actions.borrow_mut(), clip, layer),
                _ => {}
            }
        }
    });
    super::run(app, ui, actions.take());
}
