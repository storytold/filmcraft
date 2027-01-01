//! Text ▸ Search: spoken words in every transcribed source of the project, including sources no
//! sequence uses. A result opens its source in the Source monitor at the words
//! (`transcript.openSearchResult`); the document is not changed.
//!
//! The search runs on a snapshot of the project, never as one long read on the UI thread. On the
//! desktop it runs in a cancellable worker thread. The web build has no worker thread yet, so it
//! reads a bounded amount of them in each frame ([`STEP_WORDS`]). A newer query or project drops
//! an unfinished search, so only the latest query's results are shown.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak, mpsc};

use craft::behavior::{SelectionChange, keyed};
use craft::ui::bars::{Bar, BarKind};
use craft::ui::contract::{Bind, CollectionEvent, Pad, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _};
use craft::ui::display::Text;
use craft::ui::layout_components::Stack;
use craft::ui::list::{LeadColumn, List, ListRow};
use craft::ui::style::SurfaceKind;
use craft::ui::text::TextField;
use filmcraft_engine::transcript_search::{self, QueryError, Report};
use filmcraft_project::{ItemId, Project};
use filmcraft_time::{FrameRate, TimeDisplay, format_time};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::PanelKind;

/// Why a search gave no report. Text is translated when shown: the worker thread has no
/// interface language.
#[derive(Debug)]
pub(crate) enum Failure {
    Query(QueryError),
    Panicked,
    Stopped,
    Spawn(String),
}

impl Failure {
    fn text(&self) -> String {
        match self {
            Failure::Query(QueryError::TooLong) => tlf!("Use a query of at most {count} bytes.", count = transcript_search::MAX_QUERY_BYTES),
            Failure::Query(QueryError::TooManyWords) => tlf!("Use at most {count} words.", count = transcript_search::MAX_QUERY_WORDS),
            Failure::Query(QueryError::BadLimit) => tl!("Search failed; the project is unchanged").to_owned(),
            Failure::Panicked => tl!("Search failed; the project is unchanged").to_owned(),
            Failure::Stopped => tl!("Search worker stopped").to_owned(),
            Failure::Spawn(error) => tlf!("Search could not start: {error}", error),
        }
    }
}

type Answer = std::result::Result<Report, Failure>;
struct Worker {
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<Answer>,
}

/// Words read per frame when searching on the UI thread: about a millisecond of work. Very long
/// words cost more of it ([`transcript_search::Scan::step`]).
const STEP_WORDS: usize = 20_000;

/// A search spread over frames on the UI thread, with the project snapshot it reads.
struct Stepped {
    project: Arc<Project>,
    scan: transcript_search::Scan,
}

pub(crate) struct Search {
    /// The frame rate of each result's source, for the answer it was read for.
    rates: Option<(Arc<Answer>, HashMap<ItemId, FrameRate>)>,
    project: Weak<Project>,
    query: String,
    changed: Option<web_time::Instant>,
    worker: Option<Worker>,
    stepped: Option<Stepped>,
    /// Search on the UI thread in steps of [`STEP_WORDS`] instead of a worker thread: the web build
    /// (no threads yet), and tests of its path.
    inline: bool,
    pub answer: Option<Arc<Answer>>,
}

impl Default for Search {
    fn default() -> Self {
        Search {
            rates: None,
            project: Weak::new(),
            query: String::new(),
            changed: None,
            worker: None,
            stepped: None,
            inline: cfg!(target_arch = "wasm32"),
            answer: None,
        }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        if let Some(w) = &self.worker {
            w.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Search {
    fn update(&mut self, project: &Arc<Project>, query: &str) -> bool {
        let project_key = Arc::downgrade(project);
        if !self.project.ptr_eq(&project_key) || self.query != query {
            self.project = project_key;
            self.query = query.to_owned();
            self.changed = Some(web_time::Instant::now());
            self.answer = None;
            if let Some(w) = &self.worker {
                w.cancel.store(true, Ordering::Relaxed);
            }
            // only the latest query's result is shown: an unfinished scan is dropped
            self.stepped = None;
        }
        if self.stepped.as_mut().is_some_and(|s| s.scan.step(&s.project, STEP_WORDS))
            && let Some(done) = self.stepped.take()
        {
            self.answer = Some(Arc::new(Ok(done.scan.into_report())));
        }
        if let Some(w) = &self.worker {
            match w.rx.try_recv() {
                Ok(answer) => {
                    if !w.cancel.load(Ordering::Relaxed) {
                        self.answer = Some(Arc::new(answer));
                    }
                    self.worker = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    if !w.cancel.load(Ordering::Relaxed) {
                        self.answer = Some(Arc::new(Err(Failure::Stopped)));
                    }
                    self.worker = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.worker.is_none() && self.stepped.is_none() && self.changed.is_some_and(|at| at.elapsed().as_millis() >= 200) {
            self.changed = None;
            if !self.query.trim().is_empty() && self.inline {
                // the first step runs next frame: this one only checks the query
                match transcript_search::Scan::new(project, &self.query, 100) {
                    Ok(scan) => self.stepped = Some(Stepped { project: project.clone(), scan }),
                    Err(error) => self.answer = Some(Arc::new(Err(Failure::Query(error)))),
                }
            } else if !self.query.trim().is_empty() {
                let project = project.clone();
                let query = self.query.clone();
                let cancel = Arc::new(AtomicBool::new(false));
                let token = cancel.clone();
                let (tx, rx) = mpsc::channel();
                let task = move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        transcript_search::search(&project, &query, 100, || !token.load(Ordering::Relaxed)).map_err(Failure::Query)
                    }))
                    .unwrap_or(Err(Failure::Panicked));
                    let _ = tx.send(result);
                };
                match std::thread::Builder::new().name("transcript-search".into()).spawn(task) {
                    Ok(_) => self.worker = Some(Worker { cancel, rx }),
                    Err(e) => self.answer = Some(Arc::new(Err(Failure::Spawn(e.to_string())))),
                }
            }
        }
        self.worker.is_some() || self.stepped.is_some() || self.changed.is_some()
    }

    /// A scan is waiting for its next step on the UI thread, so the next frame should come now.
    fn stepping(&self) -> bool {
        self.stepped.is_some()
    }
}

/// The frame rate of each result's source, read once per answer rather than for every row in every
/// frame.
fn rates_for(session: &filmcraft_engine::Session, answer: &Answer) -> HashMap<ItemId, FrameRate> {
    let mut rates = HashMap::new();
    if let Ok(report) = answer {
        for hit in &report.matches {
            rates.entry(hit.item).or_insert_with(|| filmcraft_engine::clip_ops::source_view(session, hit.item).map(|v| v.rate).unwrap_or_default());
        }
    }
    rates
}

/// Keep a query within the engine's byte limit (the field counts characters, the engine bytes), at
/// a character boundary: a typed, pasted or `ui.set` query is searched, not refused.
fn clamp_query(query: &mut String) {
    if query.len() > transcript_search::MAX_QUERY_BYTES {
        let mut end = transcript_search::MAX_QUERY_BYTES;
        while !query.is_char_boundary(end) {
            end -= 1;
        }
        query.truncate(end);
    }
}

/// What the status lines say: the result count and any notice, a refusal, or what the tab does.
fn status(answer: Option<&Answer>, busy: bool) -> Vec<String> {
    match answer {
        None if busy => vec![tl!("Searching…").to_string()],
        None => vec![tl!("Find spoken words in any transcribed source, including unused clips.").to_string()],
        Some(Err(failure)) => vec![failure.text()],
        Some(Ok(report)) => {
            let (count, sources, missing) = (report.matches.len(), report.transcribed_sources, report.untranscribed_sources);
            let mut lines = vec![if count == 1 {
                tlf!("1 result · {sources} transcribed · {missing} not transcribed", sources, missing)
            } else {
                tlf!("{count} results · {sources} transcribed · {missing} not transcribed", count, sources, missing)
            }];
            if report.incomplete {
                lines.push(tl!("Search limit reached. Refine your query.").to_string());
            }
            if report.skipped_words > 0 {
                lines.push(tlf!("{count} words over 8 KB were not searched.", count = report.skipped_words));
            }
            if report.out_of_range_matches > 0 {
                lines.push(tlf!("{count} matches lie outside their source and are not listed.", count = report.out_of_range_matches));
            }
            lines
        }
    }
}

pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: egui::Rect) {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("text-search"));
    clamp_query(&mut app.ui.project_transcript_query);
    let mut open: Option<Value> = None;
    let mut semantic_jump: Option<(i64, usize, usize)> = None;
    Stack::new().fill().show(&mut child, |ui, _| {
        Bar::new(tl!("Search"), BarKind::Tool).show(ui, |ui, _| {
            // Select Find Box focuses the shown tab's search field by the Text panel's find key.
            let mut field = TextField::search(tl!("Search all source transcripts"), Bind::bound(&mut app.ui.project_transcript_query))
                .placeholder(if app.ui.transcript_ai.semantic_search_enabled { "Search by meaning / concept…" } else { tl!("Search") })
                .automation_key("text.search.query");
            if let Some(key) = crate::panels::keyboard::find_key(PanelKind::Text) {
                field = field.doc_key(key);
            }
            field.show(ui);
            craft::ui::choice::Checkbox::new(Bind::bound(&mut app.ui.transcript_ai.semantic_search_enabled))
                .label("Semantic (AI)")
                .automation_key("text.search.semantic")
                .show(ui);
        });
        clamp_query(&mut app.ui.project_transcript_query);

        if app.ui.transcript_ai.semantic_search_enabled {
            let query = app.ui.project_transcript_query.trim().to_string();
            if query != app.ui.transcript_ai.semantic_last_query {
                app.ui.transcript_ai.semantic_last_query = query.clone();
                if query.is_empty() {
                    app.ui.transcript_ai.semantic_hits.clear();
                    app.ui.transcript_ai.semantic_embedder.clear();
                } else if let Ok(v) = app.session.execute("transcript.semanticSearch", json!({"query": query, "limit": 25})) {
                    app.ui.transcript_ai.semantic_embedder = v["embedder"].as_str().unwrap_or("local").to_string();
                    app.ui.transcript_ai.semantic_hits = serde_json::from_value(v["hits"].clone()).unwrap_or_default();
                }
            }
            let status_line = if query.is_empty() {
                "Search the active sequence transcript by topic or meaning (100% local).".to_string()
            } else {
                format!(
                    "{} semantic match(es) · embedder: {}",
                    app.ui.transcript_ai.semantic_hits.len(),
                    if app.ui.transcript_ai.semantic_embedder.is_empty() { "local" } else { &app.ui.transcript_ai.semantic_embedder }
                )
            };
            Bar::new(tl!("Search status"), BarKind::Status).show(ui, |ui, _| {
                Text::new(status_line.clone()).show(ui);
            });
            let rate = app.session.sequence_rate();
            let df = app.session.active_sequence().is_some_and(|seq| seq.settings.drop_frame);
            let hits = app.ui.transcript_ai.semantic_hits.clone();
            let indices: Vec<usize> = (0..hits.len()).collect();
            let source = keyed(&indices, |index| *index);
            let mut shown = None;
            Stack::new().fill().pad(Pad::Control).show(ui, |ui, _| {
                Stack::new().fill().surface(SurfaceKind::Sunken).pad(Pad::Control).show(ui, |ui, _| {
                    shown = Some(List::new("Semantic search results").select(SelectMode::Single).striped(true).empty("No matching topics.").show_items(
                        ui,
                        &source,
                        &mut |index, icx| {
                            let Some(hit) = hits.get(*index) else { return ListRow::spacer() };
                            let tc = |t| format_time(filmcraft_time::Tick(t), rate, df, TimeDisplay::Timecode, 48_000);
                            let pct = (hit.score * 100.0).round() as u32;
                            let sp = hit.speaker.as_deref().unwrap_or("Speaker");
                            ListRow::new(hit.snippet.clone())
                                .accessible_name(format!("{}% · {} · {} · {}", pct, sp, tc(hit.start_tick), hit.snippet))
                                .automation_key(format!("text.search.semanticResult.{index}"))
                                .striped(icx.row.striped)
                                .lead_column(LeadColumn::new("00:00:00:00").time(tc(hit.start_tick)).text(format!("{pct}% · {sp}")))
                        },
                    ));
                });
            });
            if let Some(out) = shown {
                for event in crate::panels::without_key_moves(ui.ctx(), &out.shown, out.events) {
                    let index = match event {
                        CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } => keys.last().copied(),
                        CollectionEvent::Picked { key, .. } | CollectionEvent::Activate(key) => Some(key),
                        _ => None,
                    };
                    if let Some(hit) = index.and_then(|i| hits.get(i)) {
                        semantic_jump = Some((hit.start_tick, hit.start_word, hit.end_word));
                    }
                }
            }
            return;
        }

        let busy = app.media_search.update(&app.session.project, &app.ui.project_transcript_query);
        if busy {
            if app.media_search.stepping() {
                ui.ctx().request_repaint();
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
            }
        }
        let answer = app.media_search.answer.clone();
        // Results arrive while focus stays in the query field: a status bar is a polite live region, so
        // screen readers hear the count, a notice or a refusal. Plain text colour: the words say it.
        Bar::new(tl!("Search status"), BarKind::Status).show(ui, |ui, _| {
            for line in status(answer.as_deref(), busy) {
                Text::new(line).show(ui);
            }
        });
        let Some(answer) = answer else { return };
        if !app.media_search.rates.as_ref().is_some_and(|(read, _)| Arc::ptr_eq(read, &answer)) {
            app.media_search.rates = Some((answer.clone(), rates_for(&app.session, &answer)));
        }
        let Ok(report) = answer.as_ref() else { return };
        let rates = app.media_search.rates.as_ref().map(|(_, rates)| rates);
        let indices: Vec<usize> = (0..report.matches.len()).collect();
        let source = keyed(&indices, |index| *index);
        let mut shown = None;
        Stack::new().fill().pad(Pad::Control).show(ui, |ui, _| {
            Stack::new().fill().surface(SurfaceKind::Sunken).pad(Pad::Control).show(ui, |ui, _| {
                shown = Some(List::new(tl!("Search results")).select(SelectMode::Single).striped(true).empty(tl!("No matching words.")).show_items(
                    ui,
                    &source,
                    &mut |index, icx| {
                        let Some(hit) = report.matches.get(*index) else { return ListRow::spacer() };
                        let rate = rates.and_then(|rates| rates.get(&hit.item)).copied().unwrap_or_default();
                        let tc = |t| format_time(t, rate, false, TimeDisplay::Timecode, 48_000);
                        // The lead column's lines aren't read out: the name carries the source and its In and Out too.
                        ListRow::new(hit.context.clone())
                            .accessible_name(format!("{} · {} · {} – {}", hit.context, hit.name, tc(hit.start), tc(hit.end)))
                            .automation_key(format!("text.search.result.{index}"))
                            .striped(icx.row.striped)
                            // the matched words' In and Out, then the source they are in
                            .lead_column(LeadColumn::new("00:00:00:00").time(tc(hit.start)).time(tc(hit.end)).text(hit.name.clone()))
                    },
                ));
            });
        });
        let Some(out) = shown else { return };
        for event in crate::panels::without_key_moves(ui.ctx(), &out.shown, out.events) {
            // A click, a double click or Enter opens a result; arrow keys only move through the list,
            // so reading the results by keyboard leaves the Source monitor alone.
            let index = match event {
                CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } => keys.last().copied(),
                CollectionEvent::Picked { key, .. } | CollectionEvent::Activate(key) => Some(key),
                _ => None,
            };
            if let Some(hit) = index.and_then(|index| report.matches.get(index)) {
                open = Some(json!({"item": hit.item.0, "from": hit.from, "to": hit.to}));
            }
        }
    });
    if let Some((tick, from_w, to_w)) = semantic_jump {
        app.session.set_playhead(filmcraft_time::Tick(tick));
        app.ui.transcript_sel = Some((from_w, to_w));
        let _ = app.session.execute("transcript.select", json!({"from": from_w, "to": to_w}));
    }
    if let Some(params) = open {
        match app.session.execute("transcript.openSearchResult", params) {
            Ok(_) => app.show_panel(PanelKind::Source),
            Err(e) => app.ui.status = tlf!("Could not open the search result: {error}", error = e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_engine::Session;

    /// A search on the UI thread in steps, as the web build runs it: it finishes in frames, with no
    /// thread to wait for. The worker thread is driven by the UI tests (`media_search_ui`).
    fn stepped() -> Search {
        let mut search = Search::default();
        search.inline = true;
        search
    }

    /// Run `query` to its answer: past the debounce, then frame by frame.
    fn finish(search: &mut Search, project: &Arc<Project>, query: &str) {
        search.update(project, query);
        search.changed = Some(web_time::Instant::now() - std::time::Duration::from_millis(250));
        for _ in 0..1000 {
            if !search.update(project, query) {
                return;
            }
        }
        panic!("search did not finish");
    }

    #[test]
    fn cached_results_survive_playhead_and_refresh_after_undo_and_replacement() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let item = s.active_sequence().unwrap().audio_tracks[0].items[0].item;
        s.execute("transcript.set", json!({"item":item.0,"transcript":{"words":[{"text":"hello","start":0,"end":100}]}})).unwrap();
        let mut cache = stepped();
        finish(&mut cache, &s.project, "hello");
        let answer = cache.answer.clone().unwrap();
        assert_eq!(answer.as_ref().as_ref().unwrap().matches.len(), 1);
        s.set_playhead(filmcraft_time::Tick(123));
        assert!(!cache.update(&s.project, "hello"));
        assert!(Arc::ptr_eq(&answer, cache.answer.as_ref().unwrap()));
        s.execute("transcript.delete", json!({"items":[item.0]})).unwrap();
        finish(&mut cache, &s.project, "hello");
        assert!(cache.answer.as_ref().unwrap().as_ref().as_ref().unwrap().matches.is_empty());
        s.undo();
        finish(&mut cache, &s.project, "hello");
        assert_eq!(cache.answer.as_ref().unwrap().as_ref().as_ref().unwrap().matches.len(), 1);
        s.execute("file.openDemoProject", json!({"force": true})).unwrap();
        finish(&mut cache, &s.project, "hello");
        assert!(cache.answer.as_ref().unwrap().as_ref().as_ref().unwrap().matches.is_empty());
    }

    #[test]
    fn the_web_path_searches_in_steps_and_a_newer_query_replaces_an_unfinished_one() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let item = s.active_sequence().unwrap().audio_tracks[0].items[0].item;
        // a long ordinary transcript whose only "needle" is its last word
        let count = 3 * STEP_WORDS;
        let words: Vec<_> = (0..count)
            .map(|i| json!({"text": if i + 1 == count { "needle" } else { "filler" }, "start": i as i64 * 1000, "end": i as i64 * 1000 + 900}))
            .collect();
        s.execute("transcript.set", json!({"item":item.0,"transcript":{"words":words}})).unwrap();
        let mut search = stepped();
        search.update(&s.project, "needle");
        search.changed = Some(web_time::Instant::now() - std::time::Duration::from_millis(250));
        search.update(&s.project, "needle");
        for _ in 0..2 {
            assert!(search.update(&s.project, "needle"), "a long search is still running");
        }
        assert!(search.stepping() && search.answer.is_none(), "it is spread over frames, not read in one");
        // a second query interrupts it, and only that query's result is shown
        assert!(search.update(&s.project, "filler"));
        assert!(!search.stepping(), "the unfinished scan is dropped at once");
        finish(&mut search, &s.project, "filler");
        let report = search.answer.as_ref().unwrap().as_ref().as_ref().unwrap();
        assert!(!report.matches.is_empty());
        assert!(report.matches.iter().all(|hit| hit.text == "filler"), "no result of the interrupted query");
        // left alone, the long search finishes over several frames and finds the last word
        finish(&mut search, &s.project, "needle");
        let report = search.answer.as_ref().unwrap().as_ref().as_ref().unwrap();
        assert_eq!(report.matches.len(), 1);
        assert_eq!(report.scanned_words, count);
    }
}
