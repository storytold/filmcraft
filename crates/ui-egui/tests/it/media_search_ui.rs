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
}

#[test]
fn search_unused_sources_and_open_a_hit_without_editing_the_document() {
    let mut d = Driver::demo();
    let item = d.app().session.active_sequence().unwrap().audio_tracks[0].items[0].item;
    d.exec(
        "transcript.set",
        json!({"item":item.0,"transcript":{"words":[
        {"text":"Hello,","start":254016000000_i64,"end":381024000000_i64},
        {"text":"world!","start":381024000000_i64,"end":508032000000_i64}]}}),
    );
    // no sequence open: the source is found though no open sequence uses it
    d.app().session.state.active_sequence = None;
    d.ok("ui.set", json!({"workspace":"Captions and Graphics"}));
    d.app().ui.text_tab = "Search".into();
    d.frames(3);
    d.ok("ui.click", json!({"id":"text.search.query"}));
    d.ok("ui.type", json!({"text":"hello world"}));
    d.wait_until("the background query's result", |d| d.ids("text.search.result.").len() == 1);
    d.snapshot("project-search");
    // screen readers find the field by name and hear the result count
    assert!(d.harness.query_by_label("Search all source transcripts").is_some(), "the query field is named");
    let count = d.harness.query_by_label_contains("1 results").expect("the result count is shown");
    assert_eq!(count.accesskit_node().live(), egui::accesskit::Live::Polite, "the result count is announced");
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

/// The result buttons' names, which are unique: each carries its source timecodes.
fn results(d: &Driver) -> Vec<String> {
    let by = By::new().role(egui::accesskit::Role::Button).label_contains("hello");
    d.harness.query_all(by).filter_map(|n| n.accesskit_node().label()).collect()
}

#[test]
fn every_result_is_listed_and_reached_by_keyboard_past_the_first_screenful() {
    let mut d = Driver::demo();
    let item = d.app().session.active_sequence().unwrap().audio_tracks[0].items[0].item;
    let tenth = 25_401_600_000_i64;
    let words: Vec<_> = (0..40).map(|i| json!({"text":"hello","start":tenth * i,"end":tenth * i + tenth / 2})).collect();
    d.exec("transcript.set", json!({"item":item.0,"transcript":{"words":words}}));
    d.app().session.state.active_sequence = None;
    d.ok("ui.set", json!({"workspace":"Captions and Graphics"}));
    d.app().ui.text_tab = "Search".into();
    d.frames(3);
    d.ok("ui.click", json!({"id":"text.search.query"}));
    d.ok("ui.type", json!({"text":"hello"}));
    d.wait_until("the background query's result", |d| !d.ids("text.search.result.").is_empty());
    d.frames(2);
    // more results than fit: every one is in the accessibility tree, not only the visible ones
    let listed = results(&d);
    assert_eq!(listed.len(), 40, "every result is listed for screen readers");
    let first = By::new().role(egui::accesskit::Role::Button).label_contains("hello");
    d.harness.query_all(first).next().unwrap().focus();
    d.frames(3);
    let last = listed.last().unwrap().clone();
    let mut reached = false;
    for _ in 0..listed.len() + 5 {
        press(&mut d, egui::Key::Tab);
        let focused = By::new().predicate(|n| n.is_focused() && n.label().as_deref() == Some(last.as_str()));
        if d.harness.query_all(focused).next().is_some() {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab moves through the results to the last one");
    let rect = d.element_rect(&format!("text.search.result.{}", listed.len() - 1)).expect("the last result is drawn");
    let field = d.element_rect("text.search.query").expect("the query field is drawn");
    let screen = d.harness.ctx.content_rect();
    let inside = rect[1] > field[1] + field[3] && rect[1] + rect[3] <= f64::from(screen.bottom());
    assert!(inside, "the focused last result is scrolled into view: {rect:?} below {field:?}, screen {screen:?}");
}

#[test]
fn query_limits_are_told_in_the_panels_words_and_a_long_query_is_kept_within_bytes() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace":"Captions and Graphics"}));
    d.app().ui.text_tab = "Search".into();
    d.frames(3);
    d.ok("ui.click", json!({"id":"text.search.query"}));
    // 400 characters of three bytes each: the field keeps the query within the engine's byte limit
    d.ok("ui.type", json!({"text":"語".repeat(400)}));
    d.frames(3);
    assert!(d.app().ui.project_transcript_query.len() <= filmcraft_engine::transcript_search::MAX_QUERY_BYTES);
    // a long query in any script is searched, not refused
    d.wait_until("the long query's result", |d| d.harness.query_by_label_contains("results ·").is_some());
    d.ok("ui.set", json!({"projectTranscriptQuery": vec!["word"; 33].join(" ")}));
    // the refusal is the panel's own translatable text, not the engine's message
    d.wait_until("the refusal", |d| d.harness.query_by_label_contains("Use at most 32 words").is_some());
}
