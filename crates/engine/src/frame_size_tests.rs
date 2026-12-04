use serde_json::json;

use crate::Session;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn size(s: &Session) -> (u32, u32) {
    let q = s.active_sequence().unwrap().settings.clone();
    (q.width, q.height)
}

fn scales(s: &Session) -> Vec<f64> {
    let q = s.active_sequence().unwrap();
    q.video_tracks
        .iter()
        .flat_map(|t| t.items.iter())
        .filter_map(|i| i.effect("motion").and_then(|m| m.param("scale")).and_then(|p| p.value.as_f64()))
        .collect()
}

#[test]
fn presets_are_listed() {
    let mut s = demo();
    let r = s.execute("sequence.frameSizes", json!({})).unwrap();
    let ids: Vec<&str> = r["presets"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["vertical", "portrait", "square", "landscape", "landscape4k"]);
}

#[test]
fn resizes_to_a_preset_and_undoes() {
    let mut s = demo();
    let before = size(&s);
    let r = s.execute("sequence.setFrameSize", json!({"preset": "vertical"})).unwrap();
    assert_eq!((r["width"].as_u64(), r["height"].as_u64()), (Some(1080), Some(1920)));
    assert_eq!(size(&s), (1080, 1920));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(size(&s), before);
}

#[test]
fn fill_crops_and_fit_does_not() {
    let mut s = demo();
    s.execute("sequence.setFrameSize", json!({"preset": "vertical", "clips": "fill"})).unwrap();
    let fill = scales(&s);
    s.execute("sequence.setFrameSize", json!({"preset": "vertical", "clips": "fit"})).unwrap();
    let fit = scales(&s);
    assert!(!fill.is_empty() && fill.len() == fit.len());
    assert!(fill.iter().zip(&fit).all(|(a, b)| a > b), "fill {fill:?} must be larger than fit {fit:?} on a landscape source in a vertical frame");
}

#[test]
fn bad_input_changes_nothing() {
    let mut s = demo();
    let before = size(&s);
    for p in [json!({"preset": "nope"}), json!({"width": 1080}), json!({"width": 4, "height": 4}), json!({"preset": "square", "clips": "stretch"}), json!({})] {
        assert!(s.execute("sequence.setFrameSize", p.clone()).is_err(), "{p}");
    }
    assert_eq!(size(&s), before);
}
