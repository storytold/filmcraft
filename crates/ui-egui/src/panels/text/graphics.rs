//! Search and edit the text layers in the active sequence.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use craft::behavior::{Selection, SelectionChange, keyed};
use craft::ui::bars::{Bar, BarKind};
use craft::ui::contract::{Bind, CollectionEvent, Pad, Politeness, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _, announce};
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

/// Where the list keeps the selection it saw last, the clip it still has to follow and the clip the user
/// chose in the list itself.
fn follow_ids() -> (egui::Id, egui::Id, egui::Id) {
    let base = egui::Id::unique("text-graphics-follow-selection");
    (base.with("previous-selection"), base, base.with("chosen-here"))
}

/// Keeps the Graphics list's record of the selection current while another Text tab is shown, so
/// returning to the Graphics tab neither follows a selection that did not change nor misses a
/// clip that was deselected and selected again meanwhile (that one is left to follow).
pub(super) fn track_selection(app: &FilmcraftApp, ui: &egui::Ui) {
    let (previous_id, follow_id, _) = follow_ids();
    let sel_clips = &app.session.state.selection;
    let previous: Option<Arc<Vec<ClipId>>> = ui.data(|d| d.get_temp(previous_id));
    if previous.as_deref() == Some(sel_clips) {
        return;
    }
    // No record yet counts as an empty selection, as in `show()`.
    if let Some((sequence, seq)) = app.session.state.active_sequence.and_then(|id| app.session.project.sequence(id).map(|seq| (id, seq))) {
        let before: HashSet<ClipId> = previous.unwrap_or_default().iter().copied().collect();
        let listed: HashSet<ClipId> = graphic_texts(seq, app.session.playhead()).iter().map(|g| g.clip).collect();
        if let Some(clip) = sel_clips.iter().copied().find(|clip| !before.contains(clip) && listed.contains(clip)) {
            ui.data_mut(|d| d.insert_temp(follow_id, (sequence, clip)));
        }
    }
    ui.data_mut(|d| d.insert_temp(previous_id, Arc::new(sel_clips.clone())));
}

/// Shows the sequence's searchable graphic text layers.
pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: egui::Rect) {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("text-graphics"));
    let project = app.session.project.clone();
    let Some((sequence, seq)) = app.session.state.active_sequence.and_then(|id| project.sequence(id).map(|seq| (id, seq))) else {
        Text::new(tl!("Open a sequence to search its graphics")).shade(Shade::Faint).show(&mut child);
        return;
    };
    let entries = graphic_texts(seq, app.session.playhead());
    let rate = seq.settings.frame_rate;
    let df = seq.settings.drop_frame;
    let display = seq.settings.display;
    let sel_clips = app.session.state.selection.clone();
    let sel_layers = app.session.state.graphic_layers.clone();
    let (previous_id, follow_id, chosen_id) = follow_ids();
    let listed_clips: HashSet<ClipId> = entries.iter().map(|g| g.clip).collect();
    let listed = |clip: &ClipId| listed_clips.contains(clip);
    // Selected layers belong to the first selected graphic clip, the one graphics commands act on
    // (it may hold only shape layers, in which case no text row is narrowed to a layer).
    let primary_clip = sel_clips.iter().copied().find(|&clip| filmcraft_engine::graphics::is_graphic(&app.session, seq, clip));
    let layer_clip = primary_clip.filter(|&clip| {
        let layers = seq.find_item(clip).map_or(0, |(_, it)| filmcraft_project::graphic::layer_indices(&it.effects).len());
        sel_layers.iter().any(|&layer| layer < layers)
    });
    // The other clips' rows are selected as a whole clip.
    let row_selected = |g: &GraphicText| if Some(g.clip) == layer_clip { sel_layers.contains(&g.layer) } else { sel_clips.contains(&g.clip) };
    // When the layer clip's selected layers are all shapes, none of its text rows is selected; the
    // reveal then takes the clip's first listed row instead of waiting for a row that cannot match.
    let layer_clip_has_selected_row = layer_clip.is_some_and(|clip| entries.iter().any(|g| g.clip == clip && sel_layers.contains(&g.layer)));
    let selected: Vec<_> = entries.iter().filter(|g| row_selected(g)).map(|g| (g.clip, g.layer)).collect();
    let selection = Selection::new(selected, None, None);
    // The selection seen last frame is recorded every frame, apart from the pending reveal below,
    // so a clip that joined the selection while a reveal waits still counts as new. The other Text
    // tabs keep the record current too (`track_selection`), so only a real change follows.
    let previous: Arc<Vec<ClipId>> = ui.data(|d| d.get_temp(previous_id)).unwrap_or_default();
    // A row picked in this list (its timecode, its row or its text) is not announced or scrolled to afterwards.
    let chosen: Option<ClipId> = ui.data_mut(|d| d.remove_temp(chosen_id));
    let unchanged = *previous == sel_clips;
    let added = if unchanged {
        None
    } else {
        let before: HashSet<ClipId> = previous.iter().copied().collect();
        let joined: Vec<ClipId> = sel_clips.iter().copied().filter(|clip| !before.contains(clip)).collect();
        if chosen.is_some_and(|clip| joined.contains(&clip)) { None } else { joined.into_iter().find(listed) }
    };
    // Follow a graphic clip that joined the selection (a click, or one added with Shift). A newer
    // one replaces a reveal that is still waiting for its row to show or a text field to let go.
    let waiting: Option<(filmcraft_project::ItemId, ClipId)> = ui.data(|d| d.get_temp(follow_id));
    let mut follow =
        added.map(|clip| (sequence, clip)).or_else(|| waiting.filter(|&(seq, clip)| seq == sequence && sel_clips.contains(&clip) && listed(&clip)));
    let actions = Rc::new(RefCell::new(Vec::<(String, Value)>::new()));
    // The clip whose text field took the keyboard in this list this frame.
    let edited = Rc::new(Cell::new(None::<ClipId>));
    let mut picked = None::<ClipId>;
    // The row the list scrolls to, with the track and time announced for it.
    let mut revealed = None::<(String, Tick)>;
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
        // Follow once when the chosen clip has a listed row. A filter or a field holding the keyboard defers the scroll.
        let target = follow
            .and_then(|(_, clip)| filtered.iter().find(|g| g.clip == clip && (row_selected(g) || Some(clip) == layer_clip && !layer_clip_has_selected_row)))
            .filter(|_| !crate::framework::field_focused(ui.ctx(), None));
        revealed = target.map(|g| (g.track.clone(), g.start));
        // The rows sit in a sunken well under the toolbar, as production set them apart from the panel (as the
        // Transcript tab's words do).
        let mut shown = None;
        Stack::new().fill().pad(Pad::Control).show(ui, |ui, _| {
            Stack::new().fill().surface(SurfaceKind::Sunken).pad(Pad::Control).show(ui, |ui, _| {
                let mut list = List::new(tl!("Graphic text")).select(SelectMode::Single).striped(true).empty(empty).selection(Bind::given(selection.clone()));
                if let Some(g) = target {
                    list = list.reveal((g.clip, g.layer));
                }
                shown = Some(list.show_items(ui, &source, &mut |key, icx| {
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
                    let edited = edited.clone();
                    let layer_selected = Some(g.clip) == layer_clip && sel_layers.contains(&g.layer);
                    let (clip, layer, at, old) = (g.clip, g.layer, g.at, g.text.clone());
                    ListRow::new(g.text.clone())
                        .automation_key(format!("{key_text}.row"))
                        .lead_key(format!("{key_text}.goto"))
                        .striped(icx.row.striped)
                        .lead_column(LeadColumn::new("00:00:00:00").time(time).text(label))
                        .label_field(field, move |out| {
                            if craft::ui::runtime::focus::is_focused(&out.response.ctx, out.response.id) {
                                // Choosing the row by editing it needs no scroll or announcement when the field lets go.
                                edited.set(Some(clip));
                                if !layer_selected {
                                    select(&mut actions.borrow_mut(), clip, layer);
                                }
                            }
                            if let Some(text) = out.events.committed().filter(|text| *text != &old) {
                                actions
                                    .borrow_mut()
                                    .push(("graphics.set".into(), json!({"clip": clip.0, "layer": layer, "props": {"text": text}, "time": at.0})));
                            }
                        })
                }));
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
                        picked = Some(g.clip);
                        actions.borrow_mut().push(("playhead.set".into(), json!({"time": g.start.0})));
                        select(&mut actions.borrow_mut(), g.clip, g.layer);
                    }
                }
                CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } => {
                    if let Some((clip, layer)) = keys.last() {
                        picked = Some(*clip);
                        select(&mut actions.borrow_mut(), *clip, *layer);
                    }
                }
                CollectionEvent::Selection { change: SelectionChange::Toggle((clip, layer)), .. } => {
                    picked = Some(clip);
                    select(&mut actions.borrow_mut(), clip, layer);
                }
                _ => {}
            }
        }
    });
    // The user chose this clip themselves: a reveal still waiting for it (a field held the keyboard) is dropped too.
    if let Some(clip) = picked.or(edited.get()) {
        ui.data_mut(|d| d.insert_temp(chosen_id, clip));
        if follow.is_some_and(|target| target.1 == clip) {
            follow = None;
            revealed = None;
        }
    }
    if let Some((track, start)) = revealed {
        announce(
            ui.ctx(),
            tlf!("Selected graphic on {track} at {timecode}", track = track, timecode = format_time(start, rate, df, display, 48_000)),
            Politeness::Polite,
        );
        follow = None;
    }
    ui.data_mut(|d| {
        if !unchanged {
            d.insert_temp(previous_id, Arc::new(sel_clips));
        }
        match follow {
            Some(target) => {
                d.insert_temp(follow_id, target);
            }
            None => {
                d.remove::<(filmcraft_project::ItemId, ClipId)>(follow_id);
            }
        }
    });
    super::run(app, ui, actions.take());
}
