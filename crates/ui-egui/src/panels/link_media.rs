//! The Link Media dialog (key `linkMedia`): the missing media of the project, a folder search and the
//! relink. The dialog is a [`StackDialog`] and reads no app state; [`poll`] feeds it the rows each
//! pass and runs the action it files (Search, Locate, Link, Offline, Offline All), so the engine is
//! only ever called from here.
//!
//! The Script-marks question (a relink the engine wants reviewed) is a child prompt of the dialog.

use std::sync::{Arc, Mutex, PoisonError};

use craft::behavior::{ColumnKey, ColumnWidth, IconId, Selection, keyed};
use craft::host::{PickRequest, Picked};
use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{
    Bind, BodyCx, ColumnSpec, Job, Pending, Props as _, Remember as _, Scroll, SelectMode, Show as _, ShowCollection as _, ShowContainer as _, Sizing, clicked,
};
use craft::ui::dialog::{Dialog, DialogId, DialogResult, DialogStack, PromptChoice, StackDialog, StandardPrompt, dialog_id};
use craft::ui::display::{Divider, Shade, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::{CellStatus, List, ListRow};
use craft::ui::patterns::form_dialogs::{PathRow, PreviewPane, PreviewState, PreviewView};
use craft::ui::primitives::IconSpec;
use craft::ui::primitives::textures::TextureCache;
use craft::ui::runtime::env::Label;
use craft::ui::sections::{DialogRole, FooterButton};
use craft::ui::table::Table;
use egui::load::SizedTexture;
use serde_json::{Value, json};

use super::dialogs::host;
use crate::FilmcraftApp;

const KEY: &str = "linkMedia";

const NAME: ColumnKey = ColumnKey::new("name");
const FILE_NAME: ColumnKey = ColumnKey::new("fileName");
const FILE_PATH: ColumnKey = ColumnKey::new("filePath");
const STATUS: ColumnKey = ColumnKey::new("status");
/// Rows the missing-media table and the candidate list show before they scroll.
const LIST_ROWS: u16 = 6;

/// What the dialog asks the app to do. The dialog never calls the engine: [`poll`] takes the action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkAction {
    /// Search the folder for the selected row's media.
    Search,
    /// Pick the file of the selected row.
    Locate,
    /// Relink the selected row to the selected candidate.
    Link,
    /// Leave the selected row offline.
    Offline,
    /// Leave every missing item offline and close.
    OfflineAll,
}

/// One missing item as the table shows it.
#[derive(Clone, Debug, PartialEq)]
struct MissingRow {
    item: u64,
    name: String,
    file_name: String,
    path: String,
    status: &'static str,
}

/// A search result for the selected row.
#[derive(Clone, Debug, PartialEq)]
struct Candidate {
    path: String,
    ok: bool,
    identity: Option<bool>,
    problems: String,
}

/// The match properties and options the search and the relink use.
#[derive(Clone, Copy, Debug)]
struct Matches {
    file_name: bool,
    extension: bool,
    clip_id: bool,
    duration: bool,
    media_start: bool,
    metadata: bool,
    align_timecode: bool,
    relink_others: bool,
}

impl Default for Matches {
    fn default() -> Self {
        Matches {
            file_name: true,
            extension: true,
            clip_id: true,
            duration: true,
            media_start: false,
            metadata: true,
            align_timecode: false,
            relink_others: true,
        }
    }
}

impl Matches {
    fn params(&self) -> Value {
        json!({
            "match": {
                "fileName": self.file_name, "extension": self.extension, "clipId": self.clip_id,
                "duration": self.duration, "mediaStart": self.media_start, "metadata": self.metadata,
            },
            "alignTimecode": self.align_timecode,
            "relinkOthers": self.relink_others,
        })
    }

    fn flag(&mut self, field: &str) -> Option<&mut bool> {
        Some(match field {
            "fileName" => &mut self.file_name,
            "extension" => &mut self.extension,
            "clipId" => &mut self.clip_id,
            "duration" => &mut self.duration,
            "mediaStart" => &mut self.media_start,
            "metadata" => &mut self.metadata,
            "alignTimecode" => &mut self.align_timecode,
            "relinkOthers" => &mut self.relink_others,
            _ => return None,
        })
    }
}

/// The relink a Locate pick answers: the params with the item, and the path picked. The pick's
/// continuation fills it; [`poll`] takes it.
type Located = Arc<Mutex<Option<(Value, String)>>>;

/// The Link Media dialog.
pub(crate) struct LinkMediaDialog {
    rows: Vec<MissingRow>,
    selected: Option<u64>,
    matches: Matches,
    folder: String,
    exact_name: bool,
    candidates: Vec<Candidate>,
    candidate: Option<usize>,
    message: String,
    /// Items the user left offline in this dialog; their rows are not listed.
    skipped: Vec<u64>,
    action: Option<LinkAction>,
    located: Located,
    /// The open Script-marks question.
    review: Option<DialogId>,
    media: Arc<filmcraft_engine::MediaPool>,
    services: Arc<dyn filmcraft_engine::Services>,
}

/// What [`poll`] takes from the dialog each pass.
struct Work {
    action: Option<LinkAction>,
    located: Option<(Value, String)>,
    slot: Located,
    item: Option<u64>,
    params: Value,
    folder: String,
    exact_name: bool,
    candidate: Option<String>,
}

/// What an action leaves in the dialog.
#[derive(Default)]
struct Update {
    /// Forget the candidates.
    clear: bool,
    /// The search result, with the candidate to select.
    found: Option<(Vec<Candidate>, Option<usize>)>,
    message: Option<String>,
    skip: Option<u64>,
    /// A relink the engine wants reviewed: its params.
    review: Option<Value>,
    /// The Script-marks question was answered.
    answered: bool,
}

impl LinkMediaDialog {
    fn new(rows: Vec<MissingRow>, skipped: Vec<u64>, media: Arc<filmcraft_engine::MediaPool>, services: Arc<dyn filmcraft_engine::Services>) -> Self {
        let selected = rows.first().map(|r| r.item);
        LinkMediaDialog {
            rows,
            selected,
            matches: Matches::default(),
            folder: String::new(),
            exact_name: true,
            candidates: Vec::new(),
            candidate: None,
            message: String::new(),
            skipped,
            action: None,
            located: Located::default(),
            review: None,
            media,
            services,
        }
    }

    fn select(&mut self, item: u64) {
        if self.selected != Some(item) {
            self.selected = Some(item);
            self.candidates.clear();
            self.candidate = None;
        }
    }

    /// Replaces the rows; the selection stays on its item while that is listed.
    fn set_rows(&mut self, rows: Vec<MissingRow>) {
        self.rows = rows;
        if !self.rows.iter().any(|r| Some(r.item) == self.selected) {
            self.selected = None;
            self.candidates.clear();
            self.candidate = None;
            if let Some(first) = self.rows.first().map(|r| r.item) {
                self.select(first);
            }
        }
    }

    fn selected_path(&self) -> Option<&str> {
        self.candidate.and_then(|c| self.candidates.get(c)).map(|c| c.path.as_str())
    }

    fn take_work(&mut self) -> Work {
        let located = self.located.lock().unwrap_or_else(PoisonError::into_inner).take();
        Work {
            action: self.action.take(),
            located,
            slot: Arc::clone(&self.located),
            item: self.selected,
            params: self.matches.params(),
            folder: self.folder.clone(),
            exact_name: self.exact_name,
            candidate: self.selected_path().map(str::to_owned),
        }
    }

    fn apply(&mut self, update: Update) {
        if update.clear {
            self.candidates.clear();
            self.candidate = None;
        }
        if let Some((candidates, selected)) = update.found {
            self.candidates = candidates;
            self.candidate = selected;
        }
        if let Some(message) = update.message {
            self.message = message;
        }
        if let Some(item) = update.skip {
            self.skipped.push(item);
        }
    }

    fn body(&mut self, ui: &mut egui::Ui) {
        Text::new(tlf!("{n} clip(s) can't find their media. Locate them, search a folder, or leave them offline.", n = self.rows.len())).show(ui);
        Stack::new().scroll(Scroll::vertical()).fill().show(ui, |ui, cx| {
            self.table(ui);
            Divider::horizontal().show(ui);
            self.match_checks(ui);
            Divider::horizontal().show(ui);
            self.search_row(ui);
            self.candidates_and_preview(ui, cx);
            if !self.message.is_empty() {
                Text::new(self.message.clone()).tone(Tone::Bad).show(ui);
            }
        });
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        let columns = vec![
            ColumnSpec::new(NAME, tl!("Clip Name"), ColumnWidth::fill(1.0)),
            ColumnSpec::new(FILE_NAME, tl!("File Name"), ColumnWidth::fill(1.0)),
            ColumnSpec::new(FILE_PATH, tl!("File Path"), ColumnWidth::fill(2.0)),
            ColumnSpec::new(STATUS, tl!("Status"), ColumnWidth::fill(1.0)),
        ];
        let items: Vec<u64> = self.rows.iter().map(|row| row.item).collect();
        let order = keyed(&items, |item: &u64| *item);
        let mut selection = self.selected.map_or_else(Selection::default, Selection::single);
        let rows = &self.rows;
        Table::<u64>::new(tl!("Missing media"), columns)
            .id_salt((KEY, "rows"))
            .select(SelectMode::Single)
            .max_rows(LIST_ROWS)
            .selection(Bind::bound(&mut selection))
            .sizing(Sizing::FillWidth)
            .show_items(ui, &order, &mut |_, icx| {
                let row = &rows[icx.at];
                ListRow::new(row.name.clone())
                    .cells(icx.cells())
                    .striped(icx.at % 2 == 1)
                    .cell(FILE_NAME, row.file_name.clone())
                    .cell(FILE_PATH, row.path.clone())
                    .cell_status(STATUS, CellStatus::new(Tone::Bad, row.status))
                    .automation_key(format!("{KEY}.row.{}", icx.at))
            });
        if let Some(item) = selection.lead {
            self.select(item);
        }
    }

    fn match_checks(&mut self, ui: &mut egui::Ui) {
        let m = &mut self.matches;
        Row::new().wrap(true).show(ui, |ui, _| {
            Text::new(tl!("Match file properties:")).show(ui);
            for (id, label, value) in [
                ("fileName", tl!("File Name"), &mut m.file_name),
                ("extension", tl!("File Extension"), &mut m.extension),
                ("clipId", tl!("Clip ID (fingerprint)"), &mut m.clip_id),
                ("duration", tl!("Duration"), &mut m.duration),
                ("mediaStart", tl!("Media Start"), &mut m.media_start),
                ("metadata", tl!("Frame Size / Rate"), &mut m.metadata),
            ] {
                Checkbox::new(Bind::bound(value)).label(label).automation_key(format!("{KEY}.match.{id}")).show(ui);
            }
        });
        Row::new().wrap(true).show(ui, |ui, _| {
            Checkbox::new(Bind::bound(&mut m.align_timecode)).label(tl!("Align Timecode")).automation_key(format!("{KEY}.alignTimecode")).show(ui);
            Checkbox::new(Bind::bound(&mut m.relink_others)).label(tl!("Relink others automatically")).automation_key(format!("{KEY}.relinkOthers")).show(ui);
        });
    }

    fn search_row(&mut self, ui: &mut egui::Ui) {
        let mut search = false;
        let mut picked = None;
        // One line, as production's: the folder field takes the width its neighbours leave.
        Row::new().fill_width().show(ui, |ui, _| {
            Text::new(tl!("Search in:")).show(ui);
            let path = PathRow::new(tl!("Folder"), Bind::bound(&mut self.folder))
                .placeholder(tl!("Folder"))
                .pick(PickRequest::folder("linkMedia.folder"))
                .automation_key(format!("{KEY}.folder"))
                .show(ui);
            picked = path.picked;
            Checkbox::new(Bind::bound(&mut self.exact_name)).label(tl!("Exact name matches only")).automation_key(format!("{KEY}.exactName")).show(ui);
            search = clicked(&Button::new(tl!("Search")).automation_key(format!("{KEY}.search")).show(ui));
        });
        if let Some(folder) = picked {
            self.folder = folder;
        }
        if search {
            self.action = Some(LinkAction::Search);
        }
    }

    fn candidates_and_preview(&mut self, ui: &mut egui::Ui, cx: &mut BodyCx<'_>) {
        let preview = self.preview(ui, cx);
        // The candidates (or the note that there are none yet) take the room before the preview, from its top, so the
        // preview stands at the end edge, as production's.
        Row::new().fill_width().show(ui, |ui, _| {
            Stack::new().sizing(Sizing::Fill).show(ui, |ui, _| self.candidates_list(ui));
            PreviewPane::state(tl!("Preview"), preview.clone(), &PreviewView::fitting()).automation_key(format!("{KEY}.preview")).show(ui);
        });
    }

    fn candidates_list(&mut self, ui: &mut egui::Ui) {
        if self.candidates.is_empty() {
            Text::new(tl!("No candidates yet — Search a folder or Locate the file.")).shade(Shade::Muted).show(ui);
            return;
        }
        let mut selection = self.candidate.map_or_else(Selection::default, Selection::single);
        let candidates = &self.candidates;
        let positions: Vec<usize> = (0..candidates.len()).collect();
        let _ = List::<usize>::new(tl!("Candidates"))
            .id_salt((KEY, "candidates"))
            .select(SelectMode::Single)
            .selection(Bind::bound(&mut selection))
            .sizing(Sizing::Content)
            .max_rows(LIST_ROWS)
            .show_items(ui, &keyed(&positions, |at: &usize| *at), &mut |_, icx| candidate_row(&candidates[icx.at], icx.at));
        self.candidate = selection.lead.or(self.candidate);
    }

    /// The selected candidate's picture, decoded one third in at a quarter scale on a job.
    fn preview(&self, ui: &egui::Ui, cx: &mut BodyCx<'_>) -> PreviewState {
        let Some(path) = self.selected_path().map(str::to_owned) else {
            return PreviewState::Empty(Label::from(tl!("Preview")));
        };
        let (media, services) = (Arc::clone(&self.media), Arc::clone(&self.services));
        let source = path.clone();
        let state = cx.pending(("link-preview", path.clone()), move || Job::new(move |_, _| decode(&media, &*services, &source))).clone();
        match state {
            Pending::Ready(image) => {
                let size = egui::vec2(image.size[0] as f32, image.size[1] as f32);
                let id = TextureCache::texture(ui.ctx(), ("link-preview", path), || image);
                PreviewState::Ready(SizedTexture::new(id, size))
            }
            Pending::Failed(error) => PreviewState::Failed(Label::from(error)),
            _ => PreviewState::Pending(None),
        }
    }
}

/// The frame of `path` one third in, at a quarter of its size.
fn decode(media: &filmcraft_engine::MediaPool, services: &dyn filmcraft_engine::Services, path: &str) -> Result<egui::ColorImage, String> {
    let source = media.open_file(path, services).map_err(|e| e.to_string())?;
    let time = filmcraft_time::Tick(source.info().duration.0 / 3);
    let frame = source.video_frame(filmcraft_media::FrameRequest { time, scale: 0.25 }).map_err(|e| e.to_string())?;
    Ok(egui::ColorImage::from_rgba_unmultiplied([frame.width as usize, frame.height as usize], &frame.to_rgba8()))
}

/// The list row of one candidate: its path with its mark, the problems as the tip.
fn candidate_row<'r>(candidate: &Candidate, at: usize) -> ListRow<'r> {
    let (icon, tone, words) = match (candidate.ok, candidate.identity) {
        (true, Some(true)) => ("check", Tone::Good, Some(tl!("same file"))),
        (true, _) => ("check", Tone::Good, Some(tl!("matches"))),
        (false, Some(false)) => ("close", Tone::Bad, Some(tl!("different file"))),
        (false, _) => ("close", Tone::Bad, None),
    };
    let name = words.map_or_else(|| candidate.path.clone(), |w| format!("{}, {w}", candidate.path));
    let mut row = ListRow::new(candidate.path.clone())
        .striped(at % 2 == 1)
        .icon(IconSpec::svg(IconId::new(icon)))
        .tone(tone)
        .accessible_name(name)
        .automation_key(format!("{KEY}.candidate.{at}"));
    if let Some(words) = words {
        row = row.trailing(words);
    }
    if !candidate.problems.is_empty() {
        row = row.tooltip(candidate.problems.clone());
    }
    row
}

impl StackDialog for LinkMediaDialog {
    type Result = LinkAction;

    fn id(&self) -> DialogId {
        dialog_id(KEY)
    }

    fn show(&mut self, ui: &mut egui::Ui, _: &DialogStack) -> Option<DialogResult<LinkAction>> {
        let buttons = [
            FooterButton::new(tl!("Offline All"), DialogRole::Other).key("offlineAll").stays_open(true),
            FooterButton::new(tl!("Offline"), DialogRole::Other).key("offline").stays_open(true),
            FooterButton::new(tl!("Cancel"), DialogRole::Cancel).key("cancel"),
            FooterButton::new(tl!("Locate…"), DialogRole::Other).key("locate").stays_open(true),
            FooterButton::new(tl!("Link"), DialogRole::Accept).key("link").stays_open(true).enabled(self.candidate.is_some()),
        ];
        // A table of the missing files over option rows: production's 760-point window, the table dialog width.
        let shown = Dialog::new(tl!("Link Media"))
            .automation_key(KEY)
            .least_width(craft::ui::contract::LeastWidth::TableDialog)
            .buttons(buttons)
            .show(ui, |ui, _| self.body(ui));
        match shown.output.picked {
            Some(0) => return Some(DialogResult::Ok(LinkAction::OfflineAll)),
            Some(1) => self.action = Some(LinkAction::Offline),
            Some(3) => self.action = Some(LinkAction::Locate),
            Some(4) => self.action = Some(LinkAction::Link),
            _ => {}
        }
        shown.output.closed.map(|_| DialogResult::Cancel)
    }

    fn key(&self) -> Option<&str> {
        Some(KEY)
    }

    fn json_fields(&self) -> Option<Value> {
        let rows: Vec<Value> =
            self.rows.iter().map(|r| json!({"item": r.item, "name": r.name, "fileName": r.file_name, "path": r.path, "status": r.status})).collect();
        let candidates: Vec<Value> =
            self.candidates.iter().map(|c| json!({"path": c.path, "ok": c.ok, "identityMatch": c.identity, "problems": c.problems})).collect();
        let m = &self.matches;
        Some(json!({
            "rows": rows,
            "row": self.rows.iter().position(|r| Some(r.item) == self.selected),
            "candidates": candidates,
            "candidate": self.candidate,
            "folder": self.folder,
            "exactName": self.exact_name,
            "fileName": m.file_name,
            "extension": m.extension,
            "clipId": m.clip_id,
            "duration": m.duration,
            "mediaStart": m.media_start,
            "metadata": m.metadata,
            "alignTimecode": m.align_timecode,
            "relinkOthers": m.relink_others,
            "message": self.message,
        }))
    }

    fn set_json_field(&mut self, _: &egui::Context, field: &str, value: Value) -> Result<(), String> {
        let flag = |value: &Value| value.as_bool().ok_or_else(|| format!("`{field}` takes true or false"));
        match field {
            "folder" => self.folder = value.as_str().ok_or("`folder` takes a path")?.to_owned(),
            "exactName" => self.exact_name = flag(&value)?,
            "row" => {
                let at = value.as_u64().ok_or("`row` takes a row number")? as usize;
                let item = self.rows.get(at).map(|r| r.item).ok_or_else(|| format!("no row {at}"))?;
                self.select(item);
            }
            "candidate" => {
                self.candidate = match value.as_u64() {
                    Some(at) if (at as usize) < self.candidates.len() => Some(at as usize),
                    Some(at) => return Err(format!("no candidate {at}")),
                    None if value.is_null() => None,
                    None => return Err("`candidate` takes a candidate number or null".into()),
                };
            }
            other => {
                let on = flag(&value)?;
                *self.matches.flag(other).ok_or_else(|| format!("the Link Media dialog has no field `{other}`"))? = on;
            }
        }
        Ok(())
    }

    fn cancelled(&mut self, _: &egui::Context) {
        *self.located.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// The missing items that are listed: all but the ones left offline in the dialog.
fn missing_rows(app: &FilmcraftApp, skipped: &[u64]) -> Vec<MissingRow> {
    app.session
        .offline
        .missing
        .iter()
        .filter(|id| !skipped.contains(&id.0))
        .filter_map(|id| {
            let item = app.session.project.item(*id)?;
            let media = item.as_media()?;
            let filmcraft_project::MediaRef::File { path } = &media.media else { return None };
            let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_string();
            Some(MissingRow {
                item: id.0,
                name: item.name.clone(),
                file_name,
                path: path.clone(),
                status: if media.offline { tl!("Offline") } else { tl!("Missing") },
            })
        })
        .collect()
}

/// Opens the dialog on the window's host; one at a time. `skipped` are the missing items that are
/// offline already and not listed.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context, skipped: Vec<u64>) {
    let rows = missing_rows(app, &skipped);
    let dialog = LinkMediaDialog::new(rows, skipped, Arc::clone(&app.session.media), Arc::clone(&app.session.services));
    // An open dialog stays as it is.
    let _ = host(ctx).with(|h| h.open_unless_open_in(ctx, dialog).ok());
}

/// Every frame: open the dialog when a project asks for it, keep its rows current, close it when
/// none is left, and run the action it filed.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let host = host(ctx);
    if let Some(closed) = host.with(|h| h.take::<LinkMediaDialog>()) {
        if closed.ok() == Some(LinkAction::OfflineAll)
            && let Err(error) = app.session.execute("media.offlineAll", json!({}))
        {
            app.ui.status = error.to_string();
        }
        app.session.offline.prompt = false;
        return;
    }
    let Some(skipped) = host.with(|h| h.get::<LinkMediaDialog>().map(|d| d.skipped.clone())) else {
        if app.session.offline.prompt {
            // Asked on open: list only the newly missing files, not the ones already offline.
            let s = &app.session;
            let skipped: Vec<u64> =
                s.offline.missing.iter().filter(|i| s.project.item(**i).and_then(|it| it.as_media()).is_some_and(|m| m.offline)).map(|i| i.0).collect();
            if missing_rows(app, &skipped).is_empty() {
                app.session.offline.prompt = false;
            } else {
                open(app, ctx, skipped);
            }
        }
        return;
    };
    let rows = missing_rows(app, &skipped);
    if rows.is_empty() {
        host.with(|h| h.close_by_id(dialog_id(KEY)));
        app.session.offline.prompt = false;
        return;
    }
    let work = host.with(|h| {
        let dialog = h.get_mut::<LinkMediaDialog>()?;
        dialog.set_rows(rows);
        Some((dialog.take_work(), dialog.review))
    });
    let Some((mut work, review)) = work else { return };
    let mut updates = Vec::new();
    if let Some(id) = review
        && let Some(answer) = host.with(|h| h.take_by_id::<StandardPrompt>(id))
    {
        updates.push(answered_review(app, answer));
    }
    if let Some((params, path)) = work.located.take() {
        updates.push(relink_to(app, params, path));
    }
    if let (Some(action), Some(item)) = (work.action, work.item) {
        updates.push(run(app, &work, action, item));
    }
    for update in updates {
        finish(&host, update);
    }
}

/// Writes `update` into the dialog and opens the Script-marks question when it asks one.
fn finish(host: &craft::ui::shell::WindowDialogs, mut update: Update) {
    let review = update.review.take();
    host.with(|h| {
        let Some(dialog) = h.get_mut::<LinkMediaDialog>() else { return };
        if update.answered {
            dialog.review = None;
        }
        dialog.apply(update);
        if let Some(params) = review {
            let id = h.open_child(script_marks_prompt(params), dialog_id(KEY));
            if let Some(dialog) = h.get_mut::<LinkMediaDialog>() {
                dialog.review = Some(id);
            }
        }
    });
}

fn run(app: &mut FilmcraftApp, work: &Work, action: LinkAction, item: u64) -> Update {
    match action {
        LinkAction::Search => search(app, work.params.clone(), &work.folder, work.exact_name, item),
        LinkAction::Locate => {
            locate(app, work.params.clone(), item, Arc::clone(&work.slot));
            Update::default()
        }
        LinkAction::Link => match work.candidate.clone() {
            Some(path) => {
                let mut params = work.params.clone();
                params["item"] = json!(item);
                relink_to(app, params, path)
            }
            None => Update::default(),
        },
        LinkAction::Offline => match app.session.execute("media.makeOffline", json!({"items": [item]})) {
            Ok(_) => Update { clear: true, skip: Some(item), ..Update::default() },
            Err(e) => Update { message: Some(e.to_string()), ..Update::default() },
        },
        // Offline All closes the dialog with its result; `poll` runs it there.
        LinkAction::OfflineAll => Update::default(),
    }
}

fn search(app: &mut FilmcraftApp, mut params: Value, folder: &str, exact_name: bool, item: u64) -> Update {
    params["folder"] = json!(folder);
    params["item"] = json!(item);
    params["exactName"] = json!(exact_name);
    match app.session.execute("media.search", params) {
        Ok(v) => {
            let candidates: Vec<Candidate> = v["results"][0]["candidates"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|c| Candidate {
                            path: c["path"].as_str().unwrap_or_default().to_string(),
                            ok: c["ok"] == json!(true),
                            identity: c["identityMatch"].as_bool(),
                            problems: c["problems"].as_array().map(|p| p.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ")).unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let selected = candidates.iter().position(|c| c.ok);
            let message = if candidates.is_empty() { tl!("Nothing found with that name.").into() } else { String::new() };
            Update { found: Some((candidates, selected)), message: Some(message), ..Update::default() }
        }
        Err(e) => Update { message: Some(e.to_string()), ..Update::default() },
    }
}

/// Asks for the file of `item`: the answer reaches the dialog's `located` slot and `poll` relinks it.
fn locate(app: &mut FilmcraftApp, mut params: Value, item: u64, located: Located) {
    params["item"] = json!(item);
    let exts: Vec<&str> =
        filmcraft_media::VIDEO_EXTENSIONS.iter().chain(filmcraft_media::AUDIO_EXTENSIONS).chain(filmcraft_media::STILL_EXTENSIONS).copied().collect();
    let request = PickRequest::open("relink").filter(tl!("Media"), &exts).by_reference();
    let hint = params.clone();
    // The hint is set before `pick`: an answer that comes before it returns clears it, and a refusal clears it below.
    app.pending_relink = Some(("media.relink".into(), hint));
    let result = app.pick(request, move |app, picked| match picked {
        Picked::Paths(paths) => {
            app.pending_relink = None;
            if let Some(path) = paths.first() {
                *located.lock().unwrap_or_else(PoisonError::into_inner) = Some((params, path.to_string_lossy().into_owned()));
            }
        }
        // The web answers by reference: the window's file intake routes it with the pending hint.
        Picked::Handles(_) => {}
        _ => app.pending_relink = None,
    });
    if let Err(error) = result {
        app.pending_relink = None;
        app.ui.status = error;
    }
}

/// Relinks `params["item"]` to `path`.
fn relink_to(app: &mut FilmcraftApp, mut params: Value, path: String) -> Update {
    params["path"] = json!(path);
    match app.session.execute("media.relink", params.clone()) {
        Ok(v) => relinked(app, &v),
        Err(e) => {
            let message = e.to_string();
            let review = message.contains(filmcraft_engine::relink::SCRIPT_MARKS_RELINK_REVIEW).then_some(params);
            Update { message: Some(message), review, ..Update::default() }
        }
    }
}

/// The status and the dialog's message after a relink.
fn relinked(app: &mut FilmcraftApp, result: &Value) -> Update {
    app.ui.status = tlf!("Linked {n} clip(s)", n = result["relinked"].as_array().map_or(0, Vec::len));
    let review_count = result["needsReview"].as_array().map_or(0, Vec::len);
    let message = if review_count == 0 {
        String::new()
    } else {
        tlf!("{n} Script-linked clip(s) still need review. Select each remaining source to relink.", n = review_count)
    };
    Update { clear: true, message: Some(message), ..Update::default() }
}

/// The Script-marks question: the relink of `params` waits for the answer.
fn script_marks_prompt(params: Value) -> StandardPrompt {
    let path = params["path"].as_str().unwrap_or_default().to_owned();
    StandardPrompt::custom(tl!("FilmCraft cannot confirm this is the same footage used by linked Lined Script takes."))
        .title(tl!("Review Script marks"))
        .paragraph(tl!("If it is the same footage, confirm the relink to preserve their marks. Otherwise cancel and replace the takes in Lined Script."))
        .paragraph(path)
        .button(PromptChoice::Proceed, tl!("Confirm Same Footage and Relink"))
        .button(PromptChoice::Cancel, tl!("Cancel relink"))
        .automation_key(format!("{KEY}.scriptMarks"))
        .tag(params)
}

fn answered_review(app: &mut FilmcraftApp, answer: DialogResult<craft::ui::dialog::PromptAnswer>) -> Update {
    let confirmed = match answer {
        DialogResult::Ok(mut answer) if answer.choice == PromptChoice::Proceed => answer.take_tag::<Value>(),
        _ => None,
    };
    let Some(mut params) = confirmed else {
        return Update { message: Some(tl!("Relink canceled; Script marks were preserved.").into()), answered: true, ..Update::default() };
    };
    params["confirmScriptSameFootage"] = json!(true);
    let update = match app.session.execute("media.relink", params) {
        Ok(v) => relinked(app, &v),
        Err(e) => Update { message: Some(e.to_string()), ..Update::default() },
    };
    Update { answered: true, ..update }
}
