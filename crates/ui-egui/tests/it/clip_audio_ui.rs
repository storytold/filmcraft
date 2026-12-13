//! Audio of video clips (#223): a selected video clip shows the Volume, Channel Volume and Panner
//! of the audio linked to it as well, as in Premiere, and the Volume line on audio clips in the
//! timeline can be dragged and keyframed.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and write PNGs there.

use crate::support::{Drive, Launch, builder, demo_session, driver, reveal_in_effect_controls, save_shot, with_shots};
use filmcraft_project::{ClipId, TrackItem};
use serde_json::json;

driver!(Driver);

/// The demo's first clip: its video on V1 and the audio linked to it on A1.
struct Pair {
    video: u64,
    audio: u64,
}

impl Driver {
    fn demo(panels: &[&str]) -> (Self, Pair) {
        let mut d = Driver::open(demo_session(), with_shots(builder().with_size(egui::vec2(1600.0, 1100.0))));
        let seq = d.exec("sequence.inspect", json!({}));
        let v = &seq["video"][0]["items"][0];
        let a = seq["audio"][0]["items"].as_array().unwrap().iter().find(|a| a["link"] == v["link"]).expect("linked audio").clone();
        let pair = Pair { video: v["clip"].as_u64().unwrap(), audio: a["clip"].as_u64().unwrap() };
        for panel in panels {
            d.ok("ui.panel.show", json!({"panel": panel}));
        }
        d.frames(3);
        (d, pair)
    }
    fn find(&mut self, id: &str) -> Option<[f64; 4]> {
        self.frames(2);
        self.element_rect(id)
    }
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.find(id).unwrap_or_else(|| panic!("no element {id}"))
    }
    fn click(&mut self, id: &str) {
        self.rect(id);
        self.ok("ui.click", json!({"id": id}));
        self.frames(3);
    }
    fn item(&self, clip: u64) -> TrackItem {
        self.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.clone()
    }
    /// The clip's Volume level: its value and its keyframes (media time, dB).
    fn level(&self, clip: u64) -> (f64, Vec<(i64, f64)>) {
        let it = self.item(clip);
        let p = it.effect("volume").unwrap().param("level").unwrap().clone();
        (p.value.as_f64().unwrap(), p.keyframes.iter().map(|k| (k.time.0, k.value.as_f64().unwrap())).collect())
    }
    fn drag(&mut self, from: (f64, f64), by: (f64, f64)) {
        self.ok("ui.drag", json!({"from": {"x": from.0, "y": from.1}, "to": {"x": from.0 + by.0, "y": from.1 + by.1}, "steps": 6}));
        self.frames(3);
    }
    fn shot(&mut self, name: &str) {
        save_shot(self, 10, &format!("{name}.png"));
    }
}

fn centre(r: [f64; 4]) -> (f64, f64) {
    (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
}

#[test]
fn effect_controls_show_the_audio_of_a_video_clip() {
    let (mut d, pair) = Driver::demo(&["EffectControls"]);
    d.exec("timeline.select", json!({"clips": [pair.video]}));
    let motion = d.rect("effectControls.effect.motion");
    let volume = d.rect("effectControls.effect.volume");
    assert!(volume[1] > motion[1], "Audio comes after Video: {volume:?} {motion:?}");
    // The port lays out only the rows in view (production registered every row): scroll to them.
    for fx in ["channel_volume", "panner"] {
        let id = format!("effectControls.effect.{fx}");
        reveal_in_effect_controls(&mut d, &id, Driver::rect);
        d.rect(&id);
    }

    // the audio rows edit the audio clip
    for fx in ["motion", "opacity", "time_remap"] {
        let id = format!("effectControls.effect.{fx}.twirl");
        reveal_in_effect_controls(&mut d, &id, Driver::rect);
        d.click(&id);
    }
    reveal_in_effect_controls(&mut d, "effectControls.volume.level.stopwatch", Driver::rect);
    d.click("effectControls.volume.level.stopwatch");
    assert!(d.item(pair.audio).effect("volume").unwrap().param("level").unwrap().is_animated());
    assert!(d.item(pair.video).effect("volume").is_none());

    // only the video selected: no audio
    d.exec("sequence.linkedSelection", json!({"on": false}));
    d.exec("timeline.select", json!({"clips": [pair.video]}));
    assert!(d.find("effectControls.effect.volume").is_none());
    d.rect("effectControls.effect.motion");
}

/// #696: Parametric EQ on a linked A/V pair shows in Effect Controls (and Custom Setup) while the
/// video clip is selected — Effect Controls used to keep only the picture clip.
#[test]
fn effect_controls_show_audio_fx_on_a_linked_pair() {
    let (mut d, pair) = Driver::demo(&["EffectControls"]);
    d.exec("timeline.select", json!({"clips": [pair.video]}));
    d.exec("effects.apply", json!({"clips": [pair.video], "effect": "parametric_eq"}));
    assert_eq!(d.item(pair.audio).effects.last().map(|e| e.effect.as_str()), Some("parametric_eq"));
    // The port lays out only the rows in view (production registered every row): scroll to each.
    for fx in ["motion", "opacity", "time_remap", "volume", "channel_volume", "panner"] {
        let id = format!("effectControls.effect.{fx}");
        reveal_in_effect_controls(&mut d, &id, Driver::rect);
        d.click(&id);
    }
    reveal_in_effect_controls(&mut d, "effectControls.effect.parametric_eq.edit", Driver::rect);
    d.rect("effectControls.effect.parametric_eq");
    d.rect("effectControls.effect.parametric_eq.edit");
}

#[test]
fn properties_show_the_audio_of_a_video_clip() {
    let (mut d, pair) = Driver::demo(&["Properties"]);
    d.exec("timeline.select", json!({"clips": [pair.video]}));
    let scale = d.rect("properties.motion.scale.addKeyframe");
    let level = d.rect("properties.volume.level.addKeyframe");
    assert!(level[1] > scale[1]);
    d.click("properties.volume.level.addKeyframe");
    assert_eq!(d.item(pair.audio).effect("volume").unwrap().param("level").unwrap().keyframes.len(), 1);

    d.exec("sequence.linkedSelection", json!({"on": false}));
    d.exec("timeline.select", json!({"clips": [pair.audio]}));
    d.rect("properties.volume.level.addKeyframe");
    assert!(d.find("properties.motion.scale.addKeyframe").is_none());
}

#[test]
fn dragging_the_volume_line_changes_the_level() {
    let (mut d, pair) = Driver::demo(&[]);
    let start = d.item(pair.audio).start;
    let (before, _) = d.level(pair.audio);
    d.shot("volume-line");
    let line = d.rect(&format!("timeline.clip.{}.volume", pair.audio));
    d.drag(centre(line), (0.0, -12.0));
    let (after, keys) = d.level(pair.audio);
    assert!(after > before + 1.0, "{before} dB → {after} dB");
    assert!(keys.is_empty());
    assert_eq!(d.item(pair.audio).start, start, "the clip did not move");
    let moved = d.rect(&format!("timeline.clip.{}.volume", pair.audio));
    assert!(moved[1] < line[1] - 8.0, "the line went up with the pointer: {line:?} → {moved:?}");
    d.shot("volume-line-dragged");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.level(pair.audio).0, before, "the drag was one undo step");
}

/// `ui.timeline.hit` on an audio clip's volume line answers the clip with the `volume` kind, as a press there edits the
/// level; off the line, on the clip's body, it answers the clip with no kind.
#[test]
fn the_timeline_probe_names_the_volume_line() {
    let (mut d, pair) = Driver::demo(&[]);
    let (x, y) = centre(d.rect(&format!("timeline.clip.{}.volume", pair.audio)));
    let hit = d.ok("ui.timeline.hit", json!({"x": x, "y": y}));
    assert_eq!((hit["hit"].as_str(), hit["clip"].as_u64(), hit["kind"].as_str()), (Some("clip"), Some(pair.audio), Some("volume")), "{hit}");
    let clip = d.rect(&format!("timeline.clip.{}", pair.audio));
    // The edge of the clip farther from the line, a few points inside it.
    let (top, bottom) = (clip[1] + 3.0, clip[1] + clip[3] - 3.0);
    let away = if y - top > bottom - y { top } else { bottom };
    let off = d.ok("ui.timeline.hit", json!({"x": x, "y": away}));
    assert_eq!(off["hit"], "clip", "{off}");
    assert_eq!(off["clip"].as_u64(), Some(pair.audio), "the same clip: {off}");
    assert!(off["edge"].is_null() && off["kind"].is_null(), "off the line the clip's body, not an edge or the line: {off}");
}

#[test]
fn volume_keyframes_on_the_timeline() {
    let (mut d, pair) = Driver::demo(&[]);
    let id = format!("timeline.clip.{}.volume", pair.audio);
    let clip = d.rect(&format!("timeline.clip.{}", pair.audio));
    let (_, y) = centre(d.rect(&id));
    // the Pen tool adds keyframes on the line
    d.ok("ui.set", json!({"tool": "Pen"}));
    for f in [0.3, 0.7] {
        d.ok("ui.click", json!({"x": clip[0] + clip[2] * f, "y": y}));
        d.frames(3);
    }
    let (_, keys) = d.level(pair.audio);
    assert_eq!(keys.len(), 2, "{keys:?}");
    d.ok("ui.set", json!({"tool": "Selection"}));

    // the line between them takes both down
    d.drag((clip[0] + clip[2] * 0.5, y), (0.0, 10.0));
    let (_, low) = d.level(pair.audio);
    assert_eq!(low.iter().map(|k| k.0).collect::<Vec<_>>(), keys.iter().map(|k| k.0).collect::<Vec<_>>());
    assert!(low[0].1 < keys[0].1 - 1.0 && (low[0].1 - low[1].1).abs() < 1e-9, "{keys:?} → {low:?}");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.level(pair.audio).1, keys);

    // a keyframe moves in time and level
    let k = d.rect(&format!("{id}.kf.1"));
    d.drag(centre(k), (40.0, -10.0));
    let (_, moved) = d.level(pair.audio);
    assert_eq!(moved[0], keys[0]);
    assert!(moved[1].0 > keys[1].0 && moved[1].1 > keys[1].1, "{keys:?} → {moved:?}");
    d.shot("volume-keyframes");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.level(pair.audio).1, keys, "the keyframe drag was one undo step");

    // right-click ▸ Delete
    d.ok("ui.click", json!({"id": format!("{id}.kf.0"), "button": "right"}));
    d.frames(3);
    d.click(&format!("{id}.kf.0.delete"));
    assert_eq!(d.level(pair.audio).1, keys[1..]);
}

/// The waveform of an imported file is kept in the media cache, so the next start shows it without reading the sound.
#[test]
fn a_waveform_is_kept_in_the_media_cache() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tone.wav");
    let sound: Vec<f32> = (0..96_000).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
    std::fs::write(&path, filmcraft_engine::previews::write_wav_f32(&sound, 48_000)).unwrap();
    let mut session = demo_session();
    session.prefs_path = Some(dir.path().join("data").join("preferences.json"));
    let mut d = Driver::open(session, builder().with_size(egui::vec2(1600.0, 1100.0)));
    let item = d.exec("file.import", json!({"paths": [path]}))["items"][0].clone();
    d.exec("timeline.place", json!({"item": item, "track": "A1", "time": 0}));
    let folder = dir.path().join("data/Media Cache").join(filmcraft_engine::peak_cache::FOLDER);
    let kept = || std::fs::read_dir(&folder).map(|files| files.flatten().filter(|f| f.path().extension().is_some_and(|e| e == "peaks")).count()).unwrap_or(0);
    for _ in 0..500 {
        d.frames(1);
        if kept() > 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("no waveform in {}", folder.display());
}
