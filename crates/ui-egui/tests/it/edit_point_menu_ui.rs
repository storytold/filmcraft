//! Headless UI test of the timeline's edit point menu (#219): right-clicking a cut between two
//! clips offers its trim types, Apply Default Transitions and Join Through Edits, as in Premiere;
//! right-clicking the body of a clip still opens the clip menu.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use filmcraft_engine::project::{ClipId, Sequence};
use serde_json::json;

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn new() -> Self {
        Self::with_height(980.0)
    }

    fn with_height(height: f32) -> Self {
        Self::open(demo_session(), builder().with_size(egui::vec2(1600.0, height)))
    }
    fn seq(&mut self) -> Sequence {
        self.harness.state_mut().session.active_sequence().unwrap().clone()
    }

    /// Right-click `clip` at its In edge, where the cut with its left neighbour is.
    fn right_click_in_edge(&mut self, clip: ClipId) {
        let at = self.ok("ui.timeline.locate", json!({"clip": clip.0, "edge": "in"}));
        self.ok("ui.click", json!({"x": at["x"], "y": at["y"], "button": "right"}));
        self.frames(3);
    }

    /// Two different clips on V1 that touch, with no transition on the cut (a cut, not a through
    /// edit): (outgoing, incoming).
    fn cut_on_v1(&mut self) -> (ClipId, ClipId) {
        let seq = self.seq();
        let tr = &seq.video_tracks[0];
        let bare = |a: ClipId, b: ClipId| !tr.transitions.iter().any(|t| t.from == Some(a) || t.to == Some(b));
        tr.items
            .windows(2)
            .find(|w| w[0].end() == w[1].start && w[0].item != w[1].item && bare(w[0].id, w[1].id))
            .map(|w| (w[0].id, w[1].id))
            .expect("two touching clips on V1")
    }
}

#[test]
fn right_clicking_a_cut_opens_the_edit_point_menu() {
    let mut d = Driver::new();
    let (a, b) = d.cut_on_v1();
    d.right_click_in_edge(b);
    for id in ["rippleIn", "rippleOut", "roll", "trimIn", "trimOut", "applyDefaultTransitions", "joinThroughEdits"] {
        assert!(d.has(&format!("timeline.editPointMenu.{id}")), "{id}");
    }
    assert!(!d.has("timeline.clipMenu.edit.cut"), "not the clip menu");
    let eps = d.harness.state_mut().session.state.edit_points.clone();
    assert_eq!(eps.len(), 2, "the picture cut and its linked sound are selected");
    assert!((eps[0].clip == a && eps[0].out) || (eps[0].clip == b && !eps[0].out), "{eps:?}");
    let seq = d.seq();
    let picture = seq.find_item(eps[0].clip).unwrap().1;
    let (track, sound) = seq.find_item(eps[1].clip).unwrap();
    assert!(seq.audio_tracks.iter().any(|t| t.id == track));
    assert!(picture.link.is_some());
    assert_eq!(sound.link, picture.link);

    // Trim In: the incoming clip's In edge, as a regular trim
    d.click("timeline.editPointMenu.trimIn");
    let ep = d.harness.state_mut().session.state.edit_points.clone();
    assert_eq!(ep.len(), 2);
    assert_eq!((ep[0].clip, ep[0].out, serde_json::to_value(ep[0].kind).unwrap()), (b, false, json!("trim")));
    assert_eq!((ep[1].out, ep[1].kind), (ep[0].out, ep[0].kind), "sound has the same trim edge and kind");

    // Apply Default Transitions puts a transition on the cut
    d.right_click_in_edge(b);
    let before = d.seq().video_tracks[0].transitions.len();
    d.click("timeline.editPointMenu.applyDefaultTransitions");
    assert_eq!(d.seq().video_tracks[0].transitions.len(), before + 1, "a transition was added");
}
