//! Project-wide transcript search through the real UI controls and source navigation (Text ▸
//! Search).
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also write `transcript-project-search*.png`.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use egui_kittest::kittest::{By, NodeT, Queryable};
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }

    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 2, &format!("transcript-{name}.png"));
    }

    /// The demo project with the Text panel's Search tab shown, no sequence open, and `words` as the
    /// transcript of the first audio clip's source, which it returns.
    fn search_tab(words: Vec<serde_json::Value>) -> (Self, filmcraft_project::ItemId) {
        let mut d = Self::demo();
        let item = d.app().session.active_sequence().unwrap().audio_tracks[0].items[0].item;
        if !words.is_empty() {
            d.exec("transcript.set", json!({"item":item.0,"transcript":{"words":words}}));
        }
        // no sequence open: a source is found though no open sequence uses it
        d.app().session.state.active_sequence = None;
        d.ok("ui.set", json!({"workspace":"Captions and Graphics"}));
        d.app().ui.text_tab = "Search".into();
        d.frames(3);
        (d, item)
    }

    /// Whether a polite live region holds a node whose name contains `text`.
    fn announced(&self, text: &str) -> bool {
        let live = By::new().predicate(|n| n.live() == egui::accesskit::Live::Polite);
        self.harness.query_all(live).any(|region| {
            let mut stack = vec![region];
            while let Some(node) = stack.pop() {
                if node.accesskit_node().label().is_some_and(|label| label.contains(text)) {
                    return true;
                }
                stack.extend(node.children());
            }
            false
        })
    }
}

#[test]
fn search_unused_sources_and_open_a_hit_without_editing_the_document() {
    let (mut d, item) = Driver::search_tab(vec![
        json!({"text":"Hello,","start":254016000000_i64,"end":381024000000_i64}),
        json!({"text":"world!","start":381024000000_i64,"end":508032000000_i64}),
    ]);
    d.ok("ui.click", json!({"id":"text.search.query"}));
    d.ok("ui.type", json!({"text":"hello world"}));
    d.wait_until("the background query's result", |d| d.ids("text.search.result.").len() == 1);
    d.snapshot("project-search");
    // screen readers find the field by name and hear the result count, though focus stays in the field
    assert!(d.harness.query_by_label("Search all source transcripts").is_some(), "the query field is named");
    assert!(d.announced("1 result ·"), "the result count is in a live region, in the singular for one");
    // the row gives the matched words' Out as well as their In (1 s to 2 s)
    let rate = filmcraft_engine::clip_ops::source_view(&d.app().session, item).unwrap().rate;
    let tc = |t| filmcraft_time::format_time(filmcraft_time::Tick(t), rate, false, filmcraft_time::TimeDisplay::Timecode, 48_000);
    let (inn, out) = (tc(254016000000), tc(508032000000));
    let shows = |d: &Driver, text: &str| d.harness.query_all(By::new().label_contains(text)).next().is_some();
    assert!(shows(&d, &inn), "the result shows where the matched words start");
    assert!(shows(&d, &out), "the result shows where the matched words end");
    let project = d.app().session.project.clone();
    d.ok("ui.click", json!({"id":"text.search.result.0"}));
    assert_eq!(d.app().session.state.source_item, Some(item));
    let rate = filmcraft_engine::clip_ops::source_view(&d.app().session, item).unwrap().rate;
    assert_eq!(d.app().session.state.source_playhead, rate.snap(filmcraft_time::Tick(254016000000)));
    assert!(std::sync::Arc::ptr_eq(&project, &d.app().session.project), "opening a result leaves the project as it was");
    d.snapshot("project-search-source");
}

fn press(d: &mut Driver, key: egui::Key) {
    for pressed in [true, false] {
        d.harness.event(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE });
        d.harness.step();
    }
    d.frames(2);
}

#[test]
fn every_result_is_reached_by_keyboard_past_the_first_screenful() {
    let tenth = 25_401_600_000_i64;
    let words: Vec<_> = (0..40).map(|i| json!({"text":"hello","start":tenth * i,"end":tenth * i + tenth / 2})).collect();
    let (mut d, item) = Driver::search_tab(words);
    d.ok("ui.click", json!({"id":"text.search.query"}));
    d.ok("ui.type", json!({"text":"hello"}));
    d.wait_until("the background query's result", |d| !d.ids("text.search.result.").is_empty());
    d.frames(2);
    let last = "text.search.result.39";
    assert!(d.element_rect(last).is_none(), "the results are more than one screenful");
    // Tab from the query field enters the results
    press(&mut d, egui::Key::Tab);
    for _ in 0..45 {
        press(&mut d, egui::Key::ArrowDown);
    }
    let rect = d.element_rect(last).expect("the last result is drawn once the keyboard reaches it");
    let field = d.element_rect("text.search.query").expect("the query field is drawn");
    let screen = d.harness.ctx.content_rect();
    let inside = rect[1] > field[1] + field[3] && rect[1] + rect[3] <= f64::from(screen.bottom());
    assert!(inside, "the last result is scrolled into view: {rect:?} below {field:?}, screen {screen:?}");
    let focused = d.harness.query_all(By::new().predicate(|n| n.is_focused())).filter_map(|n| n.accesskit_node().bounding_box()).collect::<Vec<_>>();
    assert!(focused.iter().any(|b| b.y0 < rect[1] + rect[3] && b.y1 > rect[1]), "keyboard focus is on the last result: {focused:?} vs {rect:?}");
    // arrow keys read through the results without moving the Source monitor
    assert_eq!(d.app().session.state.source_item, None, "moving through the results opens none of them");
    // Enter opens the result the keyboard is on
    press(&mut d, egui::Key::Enter);
    assert_eq!(d.app().session.state.source_item, Some(item), "Enter opens the focused result");
    let rate = filmcraft_engine::clip_ops::source_view(&d.app().session, item).unwrap().rate;
    assert_eq!(d.app().session.state.source_playhead, rate.snap(filmcraft_time::Tick(tenth * 39)), "at the last result's words");
}

/// Arrow navigation leaves the Source monitor alone, while a requested click opens its result.
#[test]
fn a_requested_search_result_opens_beside_an_arrow_key() {
    let second = filmcraft_time::TICKS_PER_SECOND;
    let words = (0..3).map(|i| json!({"text":"hello", "start":i * second, "end":i * second + second / 2})).collect();
    let (mut d, item) = Driver::search_tab(words);
    d.ok("ui.click", json!({"id":"text.search.query"}));
    d.ok("ui.type", json!({"text":"hello"}));
    d.wait_until("the background query's results", |d| d.ids("text.search.result.").len() == 3);
    press(&mut d, egui::Key::Tab);
    press(&mut d, egui::Key::ArrowDown);
    assert_eq!(d.app().session.state.source_item, None, "an arrow key opens no result");

    let click = d.requested_click("text.search.result.2");
    let arrow = egui::Event::Key { key: egui::Key::ArrowUp, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
    d.harness.input_mut().events.extend([arrow, click]);
    d.frames(3);
    assert_eq!(d.app().session.state.source_item, Some(item));
    let rate = filmcraft_engine::clip_ops::source_view(&d.app().session, item).unwrap().rate;
    assert_eq!(d.app().session.state.source_playhead, rate.snap(filmcraft_time::Tick(2 * second)), "at the clicked result");
}

#[test]
fn query_limits_are_told_in_the_panels_words_and_a_long_query_is_kept_within_bytes() {
    let (mut d, _) = Driver::search_tab(Vec::new());
    d.ok("ui.click", json!({"id":"text.search.query"}));
    // 600 characters of two bytes each: the field keeps the query within the engine's byte limit
    d.ok("ui.type", json!({"text":"é".repeat(600)}));
    d.frames(3);
    assert!(d.app().ui.project_transcript_query.len() <= filmcraft_engine::transcript_search::MAX_QUERY_BYTES);
    // a long query in any script is searched, not refused
    d.wait_until("the long query's result", |d| d.announced("results ·"));
    d.ok("ui.set", json!({"projectTranscriptQuery": vec!["word"; 33].join(" ")}));
    // the refusal is the panel's own translatable text, not the engine's message, and it is announced
    d.wait_until("the refusal", |d| d.announced("Use at most 32 words"));
}
