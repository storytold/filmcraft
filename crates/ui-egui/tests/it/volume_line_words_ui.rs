//! What a clip's Volume line tells assistive tools: a rect with a height, and the level it plays at in dB.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use filmcraft_project::ClipId;
use serde_json::json;

driver!(Driver);

impl Driver {
    /// The demo with its first linked audio clip: (driver, that audio clip).
    fn demo() -> (Self, u64) {
        let mut d = Driver::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1100.0)));
        let seq = d.exec("sequence.inspect", json!({}));
        let v = &seq["video"][0]["items"][0];
        let a = seq["audio"][0]["items"].as_array().unwrap().iter().find(|a| a["link"] == v["link"]).expect("linked audio").clone();
        d.frames(3);
        (d, a["clip"].as_u64().unwrap())
    }
    /// The clip's static Volume level in dB.
    fn level(&self, clip: u64) -> f64 {
        let seq = self.harness.state().session.active_sequence().unwrap().clone();
        let it = seq.find_item(ClipId(clip)).unwrap().1.clone();
        it.effect("volume").unwrap().param("level").unwrap().value.as_f64().unwrap()
    }
    /// The words the Volume line of `clip` reads its level in, `None` when it reads none.
    fn line_words(&mut self, clip: u64) -> Option<String> {
        let id = format!("timeline.clip.{clip}.volume");
        self.frames(2);
        let line = self.find_element(&id).unwrap_or_else(|| panic!("no element {id}"));
        line["value"].as_str().map(str::to_owned)
    }
}

/// Seconds as the engine's ticks.
fn ticks(seconds: f64) -> i64 {
    filmcraft_time::Tick::from_seconds_f64(seconds).0
}

/// Regression: a clip's Volume line had a rect 0 tall and read its bare 0 to 1 place on the fader, so a screen reader
/// read 0 dB as "60%". The line has a height, reads the level the clip plays at in dB, follows a change of it, and reads
/// no one level while the level is animated.
#[test]
fn the_volume_line_reads_its_level_in_decibels() {
    let (mut d, audio) = Driver::demo();
    let id = format!("timeline.clip.{audio}.volume");
    d.frames(2);
    let line = d.element_rect(&id).unwrap_or_else(|| panic!("no element {id}"));
    assert!(line[3] > 0.0, "the line's rect has a height: {line:?}");
    let before = d.level(audio);
    let words = d.line_words(audio).expect("the line reads its level in words");
    assert!(words.starts_with(&format!("{before:.1}")) && words.contains("dB"), "{before} dB reads {words:?}");
    let lower = before - 6.0;
    d.exec("effects.setParam", json!({"clip": audio, "effect": "volume", "param": "level", "value": lower}));
    let changed = d.line_words(audio).expect("the line still reads its level");
    assert!(changed.starts_with(&format!("{lower:.1}")) && changed != words, "{lower} dB reads {changed:?}, was {words:?}");
    let start = d.harness.state().session.active_sequence().unwrap().find_item(ClipId(audio)).unwrap().1.start.0;
    for (at, level) in [(0.2, -20.0), (0.6, 0.0)] {
        d.exec("effects.addKeyframe", json!({"clip": audio, "effect": "volume", "param": "level", "time": start + ticks(at), "value": level}));
    }
    assert_eq!(d.line_words(audio), None, "an animated level reads no one level");
}
