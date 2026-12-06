//! Project-wide transcript search through the real UI controls and source navigation (Text ▸
//! Search).
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also write `transcript-project-search*.png`.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use egui_kittest::kittest::{NodeT, Queryable};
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
