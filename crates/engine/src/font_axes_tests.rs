//! Variable-font axis values on title text layers and caption tracks: the set commands, axis
//! keyframes, saved text styles and static fonts.

use serde_json::{Value, json};

use crate::{EngineError, Session};
use filmcraft_project::graphic::{LayerContent, TEXT_LAYER, eval_layer};
use filmcraft_project::{ClipId, TrackId};
use filmcraft_text::fonts::{self, VARIABLE_FAMILY};
use filmcraft_time::Tick;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn wght() -> fonts::FontAxis {
    fonts::axes(VARIABLE_FAMILY, "Regular").into_iter().find(|a| a.tag == "wght").expect("wght axis")
}

/// A title clip with one text layer in `font`.
fn title(s: &mut Session, font: &str) -> u64 {
    let clip = s.execute("graphics.newText", json!({"text": "Hi", "seconds": 2})).unwrap()["clip"].as_u64().unwrap();
    s.execute("graphics.set", json!({"clip": clip, "layer": 0, "props": {"font": font}})).unwrap();
    clip
}

fn text_index(s: &Session, clip: u64) -> usize {
    let (_, it) = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap();
    it.effects.iter().position(|e| e.effect == TEXT_LAYER).unwrap()
}

/// The layer's axis values as the renderer reads them at media time `t`.
fn axes_at(s: &Session, clip: u64, t: Tick) -> std::collections::BTreeMap<String, f32> {
    let q = s.active_sequence().unwrap();
    let (_, it) = q.find_item(ClipId(clip)).unwrap();
    match eval_layer(&it.effects[text_index(s, clip)], t, (q.settings.width, q.settings.height)).unwrap().content {
        LayerContent::Text(t) => t.axes,
        LayerContent::Shape(_) => panic!("not text"),
    }
}

fn set_axis(s: &mut Session, clip: u64, v: f64) -> Value {
    s.execute("graphics.setFontAxis", json!({"clip": clip, "tag": "wght", "value": v})).unwrap()
}

#[test]
fn set_axis_clamps() {
    let mut s = demo();
    let clip = title(&mut s, VARIABLE_FAMILY);
    let a = wght();
    set_axis(&mut s, clip, f64::from(a.max) * 10.0);
    let high = axes_at(&s, clip, Tick::ZERO)["wght"];
    assert!(high <= a.max && high > a.default, "{high} inside {a:?}");
    set_axis(&mut s, clip, -1.0);
    let low = axes_at(&s, clip, Tick::ZERO)["wght"];
    assert!(low >= a.min && low < high, "{low} inside {a:?}");
    // a tag the font lacks is refused
    assert!(s.execute("graphics.setFontAxis", json!({"clip": clip, "tag": "zzzz", "value": 1.0})).is_err());
}

#[test]
fn axis_keyframes_interpolate() {
    let mut s = demo();
    let clip = title(&mut s, VARIABLE_FAMILY);
    set_axis(&mut s, clip, 400.0);
    let start = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.start;
    let effect = text_index(&s, clip);
    for (t, v) in [(start, 100.0), (start + Tick::from_seconds_f64(1.0), 900.0)] {
        s.execute("effects.setParam", json!({"clip": clip, "effect": effect, "param": "font.axis.wght", "value": v, "keyframe": true, "time": t.0})).unwrap();
    }
    let (_, it) = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap();
    let kf: Vec<Tick> = it.effects[effect].param("font.axis.wght").unwrap().keyframes.iter().map(|k| k.time).collect();
    assert_eq!(kf.len(), 2);
    let (a, b) = (axes_at(&s, clip, kf[0])["wght"], axes_at(&s, clip, kf[1])["wght"]);
    let mid = axes_at(&s, clip, Tick((kf[0].0 + kf[1].0) / 2))["wght"];
    assert!(a < mid && mid < b, "{a} < {mid} < {b}");
    // linear: halfway in time is halfway in value
    assert!((mid - (a + b) / 2.0).abs() < 1.0, "{mid} is halfway between {a} and {b}");
}

#[test]
fn text_style_carries_axes() {
    let mut s = demo();
    let from = title(&mut s, VARIABLE_FAMILY);
    set_axis(&mut s, from, 750.0);
    let id = s.execute("textStyle.create", json!({"name": "Heavy", "clip": from})).unwrap()["id"].as_u64().unwrap();
    let style = s.project.text_styles.iter().find(|t| t.id.0 == id).unwrap();
    assert_eq!(style.axes.get("wght").copied(), Some(axes_at(&s, from, Tick::ZERO)["wght"]));

    // a title the style is applied to draws at the style's weight
    let to = title(&mut s, VARIABLE_FAMILY);
    assert_ne!(axes_at(&s, to, Tick::ZERO).get("wght"), axes_at(&s, from, Tick::ZERO).get("wght"));
    s.execute("textStyle.apply", json!({"id": id, "clip": to})).unwrap();
    assert_eq!(axes_at(&s, to, Tick::ZERO).get("wght"), axes_at(&s, from, Tick::ZERO).get("wght"));
    let modified = |s: &Session| {
        let (_, it) = s.active_sequence().unwrap().find_item(ClipId(to)).unwrap();
        crate::text_styles::text_layer_is_modified(&s.project, &it.effects[text_index(s, to)])
    };
    assert!(!modified(&s));
    // a local axis edit counts as a modification
    set_axis(&mut s, to, 300.0);
    assert!(modified(&s));

    // caption tracks carry axes the same way
    let track = s.execute("captions.newTrack", json!({})).unwrap()["track"].as_u64().unwrap();
    s.execute("captions.setStyle", json!({"track": track, "font": VARIABLE_FAMILY})).unwrap();
    s.execute("textStyle.apply", json!({"id": id, "captionTrack": track})).unwrap();
    let cap = |s: &Session| s.active_sequence().unwrap().caption_track(TrackId(track)).unwrap().style.clone();
    assert_eq!(cap(&s).axes.get("wght"), style_wght(&s, id).as_ref());
    assert!(!crate::text_styles::caption_track_is_modified(&s.project, &cap(&s)));
    s.execute("captions.setFontAxis", json!({"track": track, "tag": "wght", "value": 300.0})).unwrap();
    assert!(crate::text_styles::caption_track_is_modified(&s.project, &cap(&s)));
}

fn style_wght(s: &Session, id: u64) -> Option<f32> {
    s.project.text_styles.iter().find(|t| t.id.0 == id).and_then(|t| t.axes.get("wght").copied())
}

#[test]
fn static_font_ignores_axis_commands() {
    let mut s = demo();
    let clip = title(&mut s, fonts::DEFAULT_FAMILY);
    let r = s.execute("graphics.setFontAxis", json!({"clip": clip, "tag": "wght", "value": 700.0}));
    assert!(matches!(&r, Err(EngineError::Disabled(_, why)) if !why.is_empty()), "{r:?}");
    assert!(axes_at(&s, clip, Tick::ZERO).is_empty());

    let track = s.execute("captions.newTrack", json!({})).unwrap()["track"].as_u64().unwrap();
    let r = s.execute("captions.setFontAxis", json!({"track": track, "tag": "wght", "value": 700.0}));
    assert!(matches!(&r, Err(EngineError::Disabled(_, why)) if !why.is_empty()), "{r:?}");
}
