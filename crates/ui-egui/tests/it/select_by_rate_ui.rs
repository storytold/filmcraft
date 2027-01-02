//! Sequence ▸ Select Clips by Frame Rate: the menu opens the window and Select selects the clips of the ticked rates.

use crate::support::{Drive, Launch, builder, driver};
use filmcraft_engine::Session;
use serde_json::json;

driver!(Driver);

#[test]
fn the_window_selects_the_clips_of_another_frame_rate() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Thirty", "fps": 30, "width": 64, "height": 36})).unwrap();
    let thirty = s.execute("file.newBarsAndTone", json!({"seconds": 2})).unwrap()["item"].clone();
    s.execute("file.newSequence", json!({"name": "Main", "fps": 25, "width": 64, "height": 36})).unwrap();
    let placed = s.execute("timeline.place", json!({"item": thirty, "track": "V1", "seconds": 0})).unwrap();
    let clip = placed["clips"][0].as_u64().unwrap();
    s.state.selection.clear();
    let mut d = Driver::open(s, builder());
    let answer = d.ok("ui.menu.invoke", json!({"id": "sequence.selectByFrameRate"}));
    assert_eq!(answer["dialog"], "selectByRate");
    d.frames(4);
    d.click("selectByRate.ok");
    d.frames(4);
    assert!(d.app().session.state.selection.iter().any(|c| c.0 == clip));
}
