//! Headless UI tests of dropping Project panel items at the Timeline's edges: over the track
//! headers a drop goes to the start of the visible time, and near the left or right edge the
//! Timeline scrolls while the item is dragged, as it does while clips are dragged.

use crate::support::{Drive, builder, demo_session, driver, launch, start, with_snapshots};
use filmcraft_project::BinEntry;
use serde_json::json;

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn new() -> Self {
        let (harness, tx) = launch(demo_session(), with_snapshots(builder()));
        start(Driver { harness, tx })
    }

    /// The first movie of the demo's Footage bin, shown in the Project panel (the bin opened in place).
    fn movie(&mut self) -> u64 {
        let p = &self.app().session.project;
        let bin = p
            .root
            .children
            .iter()
            .find_map(|e| match e {
                BinEntry::Bin(b) if b.name == "Footage" => Some(b.clone()),
                _ => None,
            })
            .expect("Footage bin");
        let movie = bin
            .children
            .iter()
            .find_map(|e| match e {
                BinEntry::Item(i) if p.item(*i).is_some_and(|it| it.has_video() && it.has_audio()) => Some(i.0),
                _ => None,
            })
            .expect("a movie in Footage");
        self.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin.id.0, "how": "inPlace"}}));
        for _ in 0..400 {
            if self.has(&format!("project.item.{movie}")) {
                return movie;
            }
            self.frames(1);
        }
        panic!("the movie never appeared in the Project panel");
    }

    /// (clip id, start) of every clip of `item` in the active sequence.
    fn clips_of(&mut self, item: u64) -> Vec<(u64, i64)> {
        let q = self.app().session.active_sequence().unwrap();
        q.all_tracks().flat_map(|t| &t.items).filter(|c| c.item.0 == item).map(|c| (c.id.0, c.start.0)).collect()
    }
}

#[test]
fn a_drop_over_the_track_headers_goes_to_the_start() {
    let mut d = Driver::new();
    let movie = d.movie();
    let before = d.clips_of(movie);
    let tracks = d.expect_rect("timeline.tracks");
    // over the V1 header, left of the track content
    let to = json!({"x": tracks[0] - 12.0, "y": tracks[1] + 12.0});
    d.ok("ui.drag", json!({"from": {"id": format!("project.item.{movie}")}, "to": to, "steps": 16}));
    d.frames(4);
    let added: Vec<i64> = d.clips_of(movie).into_iter().filter(|c| !before.contains(c)).map(|(_, start)| start).collect();
    assert!(!added.is_empty(), "the drop over the headers placed the movie");
    assert!(added.iter().all(|start| *start == 0), "the new clips start at the start of the visible time: {added:?}");
}

#[test]
fn dragging_an_item_to_the_right_edge_scrolls_the_timeline() {
    let mut d = Driver::new();
    let movie = d.movie();
    d.app().ui.timeline.scroll = 0.0;
    d.app().ui.timeline.target_scroll = 0.0;
    let tracks = d.expect_rect("timeline.tracks");
    let to = json!({"x": tracks[0] + tracks[2] - 4.0, "y": tracks[1] + 12.0});
    d.ok("ui.drag", json!({"from": {"id": format!("project.item.{movie}")}, "to": to, "steps": 24}));
    d.frames(2);
    assert!(d.app().ui.timeline.scroll > 0.0, "the Timeline scrolled toward later time");
}

#[test]
fn dragging_an_item_over_the_headers_does_not_scroll_the_timeline() {
    let mut d = Driver::new();
    let movie = d.movie();
    d.app().ui.timeline.scroll = 100.0;
    d.app().ui.timeline.target_scroll = 100.0;
    d.frames(2);
    let before = d.app().ui.timeline.scroll;
    let tracks = d.expect_rect("timeline.tracks");
    let to = json!({"x": tracks[0] - 12.0, "y": tracks[1] + 12.0});
    d.ok("ui.drag", json!({"from": {"id": format!("project.item.{movie}")}, "to": to, "steps": 16}));
    d.frames(2);
    assert_eq!(d.app().ui.timeline.scroll, before, "a header drop must not trigger edge scrolling");
}
