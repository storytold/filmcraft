//! Project search runs on a snapshot, off the redraw path. On desktop it runs in a cancellable
//! worker thread. The web build has no worker thread yet, so it reads a bounded number of words in
//! each frame ([`STEP_WORDS`]); a newer query or project drops the unfinished scan.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak, mpsc};

use egui::Rect;
use filmcraft_engine::transcript_search::{self, QueryError, Report};
use filmcraft_project::Project;
use serde_json::json;

use crate::FilmcraftApp;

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

/// Words read per frame when searching on the UI thread: about a millisecond of work.
const STEP_WORDS: usize = 20_000;

/// A search spread over frames on the UI thread, with the project snapshot it reads.
struct Stepped {
    project: Arc<Project>,
    scan: transcript_search::Scan,
}

pub(crate) struct Search {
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
        Search { project: Weak::new(), query: String::new(), changed: None, worker: None, stepped: None, inline: cfg!(target_arch = "wasm32"), answer: None }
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
                // the first step runs next frame: this one only checks the query and counts sources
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

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(10.0)).id_salt("project-transcript-search"));
    let response = child.add(
        egui::TextEdit::singleline(&mut app.ui.project_transcript_query)
            .hint_text(tl!("Search all source transcripts"))
            .char_limit(transcript_search::MAX_QUERY_BYTES)
            .desired_width(f32::INFINITY),
    );
    // the engine limits bytes, `char_limit` characters: keep a pasted or typed query within both
    let query = &mut app.ui.project_transcript_query;
    if query.len() > transcript_search::MAX_QUERY_BYTES {
        let mut end = transcript_search::MAX_QUERY_BYTES;
        while !query.is_char_boundary(end) {
            end -= 1;
        }
        query.truncate(end);
    }
    // the hint is not a name: screen readers get the field's purpose
    let response = crate::widgets::accessible_name(response, tl!("Search all source transcripts"));
    app.auto.add("text.search.query", response.rect, "Search all source transcripts");
    let busy = app.media_search.update(&app.session.project, &app.ui.project_transcript_query);
    if busy {
        let r = child.label(tl!("Searching…"));
        announce(&r);
        if app.media_search.stepping() {
            ui.ctx().request_repaint();
        } else {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
        }
    }
    let answer = app.media_search.answer.clone();
    let mut open = None;
    match answer.as_deref() {
        None if !busy => {
            child.label(tl!("Find spoken words in any transcribed source, including unused clips."));
        }
        Some(Err(failure)) => {
            // plain text colour: the danger token is under 4.5:1 on panels, and the words say it
            let r = child.label(failure.text());
            announce(&r);
        }
        Some(Ok(report)) => {
            let r = child.label(tlf!(
                "{count} results · {sources} transcribed · {missing} not transcribed",
                count = report.matches.len(),
                sources = report.transcribed_sources,
                missing = report.untranscribed_sources
            ));
            announce(&r);
            if report.incomplete {
                let r = child.label(tl!("Search limit reached. Refine your query."));
                announce(&r);
            }
            if report.skipped_words > 0 {
                let r = child.label(tlf!("{count} words over 8 KB were not searched.", count = report.skipped_words));
                announce(&r);
            }
            if report.out_of_range_matches > 0 {
                let r = child.label(tlf!("{count} matches lie outside their source and are not listed.", count = report.out_of_range_matches));
                announce(&r);
            }
            let height = child.available_height().max(0.0);
            // Every row is laid out (at most 100), so Tab reaches results below the first screenful
            // and the accessibility tree lists them all; long names and excerpts wrap and grow a row.
            egui::ScrollArea::vertical().max_height(height).show(&mut child, |ui| {
                for (index, hit) in report.matches.iter().enumerate() {
                    let rate = filmcraft_engine::clip_ops::source_view(&app.session, hit.item).map(|v| v.rate).unwrap_or_default();
                    let tc = |t| filmcraft_time::format_time(t, rate, false, filmcraft_time::TimeDisplay::Timecode, 48_000);
                    let label = format!("{} · {} – {}\n{}", hit.name, tc(hit.start), tc(hit.end), hit.context);
                    let r = ui.add(egui::Button::new(label).wrap().min_size(egui::vec2(ui.available_width(), 62.0)));
                    if r.gained_focus() {
                        r.scroll_to_me(None);
                    }
                    app.auto.add(&format!("text.search.result.{index}"), r.rect, &hit.text);
                    if r.clicked() {
                        open = Some(json!({"item":hit.item.0,"from":hit.from,"to":hit.to}));
                    }
                }
            });
        }
        _ => {}
    }
    if let Some(params) = open {
        match app.session.execute("transcript.openSearchResult", params) {
            Ok(_) => app.show_panel(crate::dock::PanelKind::Source),
            Err(e) => app.ui.status = e.to_string(),
        }
    }
}

/// Results arrive while focus stays in the query field: screen readers announce them.
fn announce(r: &egui::Response) {
    r.ctx.accesskit_node_builder(r.id, |node| node.set_live(egui::accesskit::Live::Polite));
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_engine::Session;

    fn finish(search: &mut Search, project: &Arc<Project>, query: &str) {
        search.update(project, query);
        search.changed = Some(web_time::Instant::now() - std::time::Duration::from_millis(250));
        for _ in 0..100 {
            if !search.update(project, query) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("search did not finish");
    }

    #[test]
    fn cached_results_survive_playhead_and_refresh_after_undo_and_replacement() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let item = s.active_sequence().unwrap().audio_tracks[0].items[0].item;
        s.execute("transcript.set", json!({"item":item.0,"transcript":{"words":[{"text":"hello","start":0,"end":100}]}})).unwrap();
        let mut cache = Search::default();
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
        s.execute("file.openDemoProject", json!({})).unwrap();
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
        let mut search = Search::default();
        search.inline = true;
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
