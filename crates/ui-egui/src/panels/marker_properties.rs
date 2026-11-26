//! Marker editing and project palette creation are separate, undoable operations.
use crate::FilmcraftApp;
use craft::timeline::interchange::MarkerKind as DialogKind;
use craft::timeline::ui::{MarkerDialog, MarkerDialogAction, MarkerDraft, MarkerFields};
use craft::timeline::{MarkerId, TimeFormat};
use craft::ui::dialog::{DialogId, DialogResult};
use craft::ui::runtime::env::Label as UiLabel;
use filmcraft_project::{HexColor, Label, Marker, MarkerKind};
use filmcraft_time::Tick;
use serde_json::json;
use std::sync::Arc;

/// What the app keeps beside the hosted Edit Marker dialog: the marker it was opened on, as it was, for the stale check.
#[derive(Clone, Debug)]
pub(crate) struct Held {
    pub owner: Owner,
    pub marker: u64,
    pub original: Marker,
    pub project: Arc<()>,
    pub dialog: DialogId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Owner {
    Sequence(u64),
    Source(u64),
}
impl Owner {
    pub fn params(self) -> serde_json::Value {
        match self {
            Self::Sequence(id) => json!({"target":"program","sequence":id}),
            Self::Source(id) => json!({"target":"source","item":id}),
        }
    }
    pub fn current(app: &FilmcraftApp, source: bool) -> Option<Self> {
        if source { app.session.state.source_item.map(|id| Self::Source(id.0)) } else { app.session.state.active_sequence.map(|id| Self::Sequence(id.0)) }
    }
    pub fn details(self, app: &FilmcraftApp) -> Option<(String, filmcraft_time::FrameRate, bool, Vec<Marker>)> {
        let id = filmcraft_project::ItemId(match self {
            Self::Sequence(id) | Self::Source(id) => id,
        });
        let item = app.session.project.item(id)?;
        match self {
            Self::Sequence(_) => {
                let q = app.session.project.sequence(id)?;
                Some((tlf!("Sequence: {name}", name = &item.name), q.settings.frame_rate, q.settings.drop_frame, q.markers.clone()))
            }
            Self::Source(_) => {
                let v = filmcraft_engine::clip_ops::source_view(&app.session, id)?;
                Some((
                    if v.media != id { tlf!("Source: {name} (shared source markers)", name = &item.name) } else { tlf!("Source: {name}", name = &item.name) },
                    v.rate,
                    app.session.project.sequence(v.media).is_some_and(|q| q.settings.drop_frame),
                    v.markers,
                ))
            }
        }
    }
}

/// Opens Edit Marker on `marker` of the active sequence.
pub fn open(app: &mut FilmcraftApp, ctx: &egui::Context, marker: &Marker) {
    if let Some(owner) = Owner::current(app, false) {
        open_owned(app, ctx, marker, owner);
    }
}

/// Opens Edit Marker on `marker` of `owner`.
pub fn open_owned(app: &mut FilmcraftApp, ctx: &egui::Context, marker: &Marker, owner: Owner) {
    open_with(app, ctx, marker, owner, None, None);
}

/// Markers in navigation order: ties on time go by id so coincident markers stay reachable.
fn sorted(mut markers: Vec<Marker>) -> Vec<Marker> {
    markers.sort_by_key(|m| (m.start, m.id.0));
    markers
}

fn kind_to_dialog(kind: MarkerKind) -> DialogKind {
    match kind {
        MarkerKind::Comment => DialogKind::Comment,
        MarkerKind::Chapter => DialogKind::Chapter,
        MarkerKind::Segmentation => DialogKind::Segmentation,
        MarkerKind::WebLink => DialogKind::WebLink,
        MarkerKind::FlashCue => DialogKind::FlashCue,
    }
}

fn kind_from_dialog(kind: DialogKind) -> MarkerKind {
    match kind {
        DialogKind::Comment => MarkerKind::Comment,
        DialogKind::Chapter => MarkerKind::Chapter,
        DialogKind::Segmentation => MarkerKind::Segmentation,
        DialogKind::WebLink => MarkerKind::WebLink,
        DialogKind::FlashCue => MarkerKind::FlashCue,
    }
}

// PLAN: assumed `labels::marker_color(Label) -> MarkerColor` beside `labels::rgba` (project-w4); no contract row names it
/// The dialog's marker colour of `label`: its index in `Label::ALL`.
fn marker_color(label: Label) -> craft::timeline::MarkerColor {
    craft::timeline::MarkerColor(Label::ALL.iter().position(|l| *l == label).and_then(|i| u8::try_from(i).ok()).unwrap_or(0))
}

// PLAN: assumed `labels::label_of(MarkerColor) -> Option<Label>` beside `labels::rgba` (project-w4); no contract row names it
/// The label at `color`'s index in `Label::ALL`, `None` past its end.
fn label_of(color: craft::timeline::MarkerColor) -> Option<Label> {
    Label::ALL.get(usize::from(color.0)).copied()
}

fn draft_of(marker: &Marker) -> MarkerDraft {
    // `MarkerDraft` is `#[non_exhaustive]`, so it is built from its default.
    let mut draft = MarkerDraft::default();
    draft.name = marker.name.clone();
    draft.comment = marker.comment.clone();
    draft.start = marker.start;
    draft.duration = marker.duration;
    draft.color = marker_color(marker.color);
    draft.author = marker.author.clone();
    draft.kind = kind_to_dialog(marker.kind);
    draft.url = marker.url.clone();
    draft.range = marker.duration > Tick::ZERO;
    draft.custom = marker.custom_color.map(|c| c.0);
    draft
}

/// Opens the dialog; `draft` and `error` carry a refused save back to the user.
fn open_with(app: &mut FilmcraftApp, ctx: &egui::Context, marker: &Marker, owner: Owner, draft: Option<MarkerDraft>, error: Option<String>) {
    let Some((title, rate, drop, markers)) = owner.details(app) else { return };
    let markers = sorted(markers);
    let index = markers.iter().position(|m| m.id.0 == marker.id.0);
    let has_previous = index.is_some_and(|i| i > 0);
    let has_next = index.is_some_and(|i| i + 1 < markers.len());
    let mut colors = super::custom_colors::available(app);
    if let Some(c) = marker.custom_color
        && !colors.contains(&c)
    {
        colors.push(c);
    }
    let colors = colors.into_iter().map(|c| (UiLabel::from(super::custom_colors::name(app, c)), c.0)).collect();
    let format = TimeFormat::timecode(rate).drop_frame(drop);
    let shown = craft::timeline::Marker {
        id: MarkerId(marker.id.0),
        start: marker.start,
        duration: marker.duration,
        name: marker.name.clone(),
        comment: marker.comment.clone(),
        color: marker_color(marker.color),
        custom: marker.custom_color.map(|c| c.0),
    };
    let mut dialog = MarkerDialog::new(&shown, format)
        .fields(MarkerFields::Review)
        .draft(draft.unwrap_or_else(|| draft_of(marker)))
        .custom_colors(colors)
        .owner(UiLabel::from(title))
        .neighbours(has_previous, has_next)
        .link_rule(filmcraft_project::marker_web_url)
        .automation_key("markerProperties");
    if let Some(error) = error {
        dialog = dialog.error(UiLabel::from(error));
    }
    let id = super::dialogs::host(ctx).with(|host| host.open(dialog));
    app.ui.marker_properties = Some(Held { owner, marker: marker.id.0, original: marker.clone(), project: app.session.project_instance.clone(), dialog: id });
}

/// Why the held dialog's marker can no longer be edited, if it cannot. Unrelated edits to other markers do not count.
fn stale(app: &FilmcraftApp, held: &Held) -> Option<&'static str> {
    if !Arc::ptr_eq(&held.project, &app.session.project_instance) {
        return Some(tl!("Marker owner is unavailable"));
    }
    let Some((_, _, _, markers)) = held.owner.details(app) else {
        return Some(tl!("Marker owner is unavailable"));
    };
    (markers.iter().find(|m| m.id.0 == held.marker) != Some(&held.original)).then(|| tl!("Marker changed or was removed. Reopen it to continue."))
}

/// Runs each pass: closes a dialog whose marker went stale, takes its answer, and serves its Add Color and Open Link requests.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    // `UiState::marker_properties` is `Option<Held>` (tl.A11).
    let Some(held) = app.ui.marker_properties.clone() else { return };
    let host = super::dialogs::host(ctx);
    let id = held.dialog;
    let result = host.with(|h| h.take_by_id::<MarkerDialog>(id));
    let open = host.with(|h| h.get_by_id::<MarkerDialog>(id).is_some());
    if let Some(reason) = stale(app, &held) {
        app.ui.status = reason.into();
        if open {
            host.with(|h| h.close_by_id(id));
        } else {
            app.ui.marker_properties = None;
        }
        return;
    }
    let Some(result) = result else {
        if !open {
            app.ui.marker_properties = None;
            return;
        }
        let wants_color = host.with(|h| h.get_mut_by_id::<MarkerDialog>(id).is_some_and(|d| d.take_add_color()));
        if wants_color {
            open_color(app, ctx);
        }
        if let Some(failure) = app.ui.failed_link.as_ref() {
            host.with(|h| {
                if let Some(dialog) = h.get_mut_by_id::<MarkerDialog>(id)
                    && filmcraft_project::marker_web_url(&dialog.draft_value().url).is_some_and(|address| address == failure.url)
                {
                    dialog.set_error(Some(UiLabel::from(failure.error.clone())));
                }
            });
        }
        return;
    };
    app.ui.marker_properties = None;
    let DialogResult::Ok(result) = result else { return };
    // The neighbours are those of the order the dialog was opened in, before the save can move the marker.
    let markers = held.owner.details(app).map(|d| sorted(d.3)).unwrap_or_default();
    let index = markers.iter().position(|m| m.id.0 == held.marker);
    let neighbour = |step: isize| index.and_then(|i| i.checked_add_signed(step)).and_then(|i| markers.get(i)).cloned();
    let previous = matches!(result.action, MarkerDialogAction::SaveAndPrevious(_));
    match result.action {
        MarkerDialogAction::Delete => {
            let mut p = held.owner.params();
            p["marker"] = json!(held.marker);
            if let Err(e) = app.session.execute("markers.delete", p) {
                app.ui.status = e.to_string();
            }
        }
        MarkerDialogAction::Save(draft) => {
            if let Err(e) = save(app, &held, &draft) {
                open_with(app, ctx, &held.original, held.owner, Some(draft), Some(e));
            }
        }
        MarkerDialogAction::SaveAndPrevious(draft) | MarkerDialogAction::SaveAndNext(draft) => {
            let step = if previous { -1 } else { 1 };
            match save(app, &held, &draft) {
                Ok(()) => {
                    if let Some(next) = neighbour(step) {
                        // The neighbour as the project holds it now, in case the save touched it.
                        let current = held.owner.details(app).and_then(|d| d.3.into_iter().find(|m| m.id.0 == next.id.0)).unwrap_or(next);
                        open_owned(app, ctx, &current, held.owner);
                    }
                }
                Err(e) => open_with(app, ctx, &held.original, held.owner, Some(draft), Some(e)),
            }
        }
        _ => {}
    }
}

/// Opens Add Custom Color over the held marker dialog.
pub(crate) fn open_color(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(id) = app.ui.marker_properties.as_ref().map(|held| held.dialog) else { return };
    if let Err(e) = super::custom_colors::open_add(app, ctx, super::custom_colors::ColorFor::Marker(id)) {
        app.ui.status = e;
    }
}

/// Navigation commits only this marker; unchanged navigation does not dirty the project or Undo.
fn save(app: &mut FilmcraftApp, held: &Held, draft: &MarkerDraft) -> Result<(), String> {
    let params = edit_params(app, held, draft)?;
    let original = &held.original;
    let color = label_of(draft.color).unwrap_or(original.color);
    let changed = draft.name != original.name
        || draft.author != original.author
        || draft.comment != original.comment
        || kind_from_dialog(draft.kind) != original.kind
        || draft.url != original.url
        || draft.start != original.start
        || draft.range != (original.duration > Tick::ZERO)
        || (draft.range && draft.duration != original.duration)
        || draft.custom != original.custom_color.map(|c| c.0)
        || (draft.custom.is_none() && color != original.color);
    if changed {
        app.session.execute("markers.edit", params).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn edit_params(app: &FilmcraftApp, held: &Held, draft: &MarkerDraft) -> Result<serde_json::Value, String> {
    let Some((_, rate, _, _)) = held.owner.details(app) else {
        return Err(tl!("Marker owner is unavailable").into());
    };
    let frames = |time: Tick| -> Result<i64, String> {
        let f = rate.frame_at(time);
        if f < 0 || f > rate.frame_at(Tick::MAX) {
            return Err(tl!("Time is outside the supported range").into());
        }
        Ok(f)
    };
    let original = &held.original;
    let mut p = held.owner.params();
    p["marker"] = json!(held.marker);
    p["name"] = json!(draft.name);
    p["comment"] = json!(draft.comment);
    p["author"] = json!(draft.author);
    p["kind"] = json!(kind_id(kind_from_dialog(draft.kind)));
    if draft.url != original.url {
        p["url"] = json!(draft.url);
    }
    p["color"] = json!(match draft.custom {
        Some(rgb) => HexColor(rgb).hex(),
        None => label_of(draft.color).unwrap_or(original.color).name().to_string(),
    });
    // Only edited times are sent, so imported subframe positions and out-of-range durations survive a rename.
    if draft.start != original.start {
        p["frame"] = json!(frames(draft.start)?);
    }
    let was_range = original.duration > Tick::ZERO;
    if !draft.range && was_range {
        p["durationFrames"] = json!(0);
    } else if draft.range && (!was_range || draft.duration != original.duration) {
        let duration = frames(draft.duration)?;
        if duration == 0 {
            return Err(tl!("A range marker needs a positive duration").into());
        }
        p["durationFrames"] = json!(duration);
    }
    Ok(p)
}

fn kind_id(kind: MarkerKind) -> &'static str {
    match kind {
        MarkerKind::Comment => "comment",
        MarkerKind::Chapter => "chapter",
        MarkerKind::Segmentation => "segmentation",
        MarkerKind::WebLink => "webLink",
        MarkerKind::FlashCue => "flashCue",
    }
}

// owed by dialogs-w8: marker_properties::swatch (panels/palette_manager.rs); remove when its readers migrate
pub(super) fn swatch(ui: &mut egui::Ui, rgb: [u8; 3], selected: bool) -> egui::Response {
    let (chip, response) = allocate_swatch(ui);
    let [r, g, b] = rgb;
    ui.painter().rect_filled(chip, 3.0, egui::Color32::from_rgb(r, g, b));
    ui.painter().rect_stroke(chip, 3.0, egui::Stroke::new(1.0, ui.visuals().text_color().gamma_multiply(0.5)), egui::StrokeKind::Outside);
    if selected {
        ui.painter().rect_stroke(chip.expand(3.0), 5.0, egui::Stroke::new(2.0, ui.visuals().text_color()), egui::StrokeKind::Outside);
    }
    response
}

// owed by dialogs-w8: marker_properties::swatch; remove when its readers migrate
fn allocate_swatch(ui: &mut egui::Ui) -> (egui::Rect, egui::Response) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::click());
    (rect.shrink(3.0), response)
}
