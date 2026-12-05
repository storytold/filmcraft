use serde_json::{Value, json};

use crate::Session;
use filmcraft_project::graphic::{LayerContent, TEXT_LAYER, eval_layer};
use filmcraft_project::{CharStyle, ClipId, ParamValue, TextStyle, TextStyleId, TrackId, resolved_look};
use filmcraft_time::Tick;

fn is_modified(p: &filmcraft_project::Project, own: &CharStyle, link: Option<TextStyleId>) -> bool {
    filmcraft_project::is_modified(p, &TextStyle { look: own.clone(), ..Default::default() }, link)
}

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

/// A title clip whose text layer is the first effect that is a text layer.
fn title(s: &mut Session) -> u64 {
    let r = s.execute("graphics.newText", json!({"seconds": 2})).unwrap();
    r["clip"].as_u64().unwrap()
}

fn text_index(s: &Session, clip: u64) -> usize {
    let (_, it) = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap();
    it.effects.iter().position(|e| e.effect == TEXT_LAYER).unwrap()
}

fn set(s: &mut Session, clip: u64, param: &str, value: Value) {
    let effect = text_index(s, clip);
    s.execute("effects.setParam", json!({"clip": clip, "effect": effect, "param": param, "value": value})).unwrap();
}

fn caption_track(s: &mut Session) -> u64 {
    s.execute("captions.newTrack", json!({})).unwrap()["track"].as_u64().unwrap()
}

/// The title's own look and link, as the inspector would read them.
fn title_look(s: &Session, clip: u64) -> (CharStyle, Option<TextStyleId>) {
    let (_, it) = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap();
    let e = &it.effects[text_index(s, clip)];
    let size = match &e.param("size").unwrap().value {
        ParamValue::Float(v) => *v as f32,
        _ => unreachable!(),
    };
    let font = match &e.param("font").map(|p| p.value.clone()) {
        Some(ParamValue::Text(f)) => Some(f.clone()),
        _ => None,
    };
    let fill = match e.param("fill_color").map(|p| p.value.clone()) {
        Some(ParamValue::Color(c)) => Some(c),
        _ => None,
    };
    (CharStyle { size: Some(size), font, fill, ..Default::default() }, e.layer.as_ref().and_then(|x| x.style))
}

fn caption_look(s: &Session, track: u64) -> (CharStyle, Option<TextStyleId>) {
    let t = s.active_sequence().unwrap().caption_track(TrackId(track)).unwrap();
    (CharStyle { size: Some(t.style.size), ..Default::default() }, t.style.style)
}

fn create_from_title(s: &mut Session, clip: u64) -> u64 {
    s.execute("textStyle.create", json!({"name": "Lower third", "from": {"clip": clip}})).unwrap()["id"].as_u64().unwrap()
}

#[test]
fn create_from_title_copies_look() {
    let mut s = demo();
    let clip = title(&mut s);
    set(&mut s, clip, "font", json!("Inter"));
    set(&mut s, clip, "size", json!(64.0));
    set(&mut s, clip, "fill_color", json!("#ffff00"));
    let id = create_from_title(&mut s, clip);
    let st = s.project.text_style(TextStyleId(id)).unwrap();
    assert_eq!(st.look.font.as_deref(), Some("Inter"));
    assert_eq!(st.look.size, Some(64.0));
    let fill = st.look.fill.unwrap();
    assert!(fill[0] > 0.9 && fill[1] > 0.9 && fill[2] < 0.1, "yellow: {fill:?}");
    assert!(st.axes.is_empty());
}

#[test]
fn update_propagates_to_title_and_caption_track() {
    let mut s = demo();
    let clip = title(&mut s);
    let track = caption_track(&mut s);
    let id = create_from_title(&mut s, clip);
    s.execute("textStyle.apply", json!({"id": id, "captionTrack": track})).unwrap();
    s.execute("textStyle.update", json!({"id": id, "size": 80.0})).unwrap();
    for (own, link) in [title_look(&s, clip), caption_look(&s, track)] {
        assert_eq!(link, Some(TextStyleId(id)));
        assert_eq!(resolved_look(&s.project, &own, link).size, Some(80.0));
        assert!(!is_modified(&s.project, &own, link));
    }
}

#[test]
fn local_override_marks_modified_and_reset_clears() {
    let mut s = demo();
    let clip = title(&mut s);
    let id = create_from_title(&mut s, clip);
    let (own, link) = title_look(&s, clip);
    assert!(!is_modified(&s.project, &own, link));
    set(&mut s, clip, "size", json!(33.0));
    let (own, link) = title_look(&s, clip);
    assert!(is_modified(&s.project, &own, link));
    // an override survives a style edit of another field
    s.execute("textStyle.update", json!({"id": id, "font": "Noto Serif"})).unwrap();
    let (own, link) = title_look(&s, clip);
    assert_eq!(own.size, Some(33.0));
    assert_eq!(own.font.as_deref(), Some("Noto Serif"));
    s.execute("textStyle.reset", json!({"clip": clip})).unwrap();
    let (own, link2) = title_look(&s, clip);
    assert_eq!(link2, link);
    assert!(!is_modified(&s.project, &own, link2));
    assert_ne!(own.size, Some(33.0));
}

#[test]
fn delete_in_use_unlinks_and_keeps_look_then_undo_relinks() {
    let mut s = demo();
    let clip = title(&mut s);
    let id = create_from_title(&mut s, clip);
    s.execute("textStyle.update", json!({"id": id, "size": 80.0})).unwrap();
    s.execute("textStyle.delete", json!({"id": id})).unwrap();
    let (own, link) = title_look(&s, clip);
    assert_eq!(link, None);
    assert!(s.project.text_styles.is_empty());
    assert_eq!(resolved_look(&s.project, &own, link).size, Some(80.0));
    s.execute("edit.undo", json!({})).unwrap();
    let (_, link) = title_look(&s, clip);
    assert_eq!(link, Some(TextStyleId(id)));
    assert!(s.project.text_style(TextStyleId(id)).is_some());
}

#[test]
fn project_without_text_styles_loads() {
    let mut s = demo();
    let clip = title(&mut s);
    // a project saved before text styles existed: no `text_styles`, no `style` links
    let mut v = serde_json::to_value(&*s.project).unwrap();
    assert!(v.get("text_styles").is_none());
    v.as_object_mut().unwrap().remove("text_styles");
    let p: filmcraft_project::Project = serde_json::from_value(v).unwrap();
    assert!(p.text_styles.is_empty());
    let id = create_from_title(&mut s, clip);
    let v = serde_json::to_value(&*s.project).unwrap();
    let back: filmcraft_project::Project = serde_json::from_value(v).unwrap();
    assert_eq!(back.text_styles.len(), 1);
    assert_eq!(back.text_styles[0].id, TextStyleId(id));
}

#[test]
fn export_import_roundtrip() {
    let dir = std::env::temp_dir().join(format!("fc-textstyles-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("styles.json");
    let mut s = demo();
    let clip = title(&mut s);
    set(&mut s, clip, "size", json!(64.0));
    let id = create_from_title(&mut s, clip);
    s.execute("textStyle.export", json!({"ids": [id], "path": path.to_string_lossy()})).unwrap();
    let file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(file["version"], 1);
    let mut other = demo();
    let r = other.execute("textStyle.import", json!({"path": path.to_string_lossy()})).unwrap();
    let new = TextStyleId(r["ids"][0].as_u64().unwrap());
    let a = s.project.text_style(TextStyleId(id)).unwrap();
    let b = other.project.text_style(new).unwrap();
    assert_eq!((&a.name, &a.look), (&b.name, &b.look));
    std::fs::remove_dir_all(&dir).ok();
}

/// The renderer reads a title's evaluated layer: after a style edit it lays the text out at the
/// style's size.
#[test]
fn render_uses_style_size() {
    let mut s = demo();
    let clip = title(&mut s);
    let id = create_from_title(&mut s, clip);
    let size = |s: &Session| {
        let q = s.active_sequence().unwrap();
        let (_, it) = q.find_item(ClipId(clip)).unwrap();
        let l = eval_layer(&it.effects[text_index(s, clip)], Tick::ZERO, (q.settings.width, q.settings.height)).unwrap();
        match l.content {
            LayerContent::Text(t) => t.size,
            _ => unreachable!(),
        }
    };
    let before = size(&s);
    s.execute("textStyle.update", json!({"id": id, "size": before * 2.0})).unwrap();
    assert!(size(&s) > before);
}

#[test]
fn caption_track_with_inexact_colour_is_not_modified_and_follows_updates() {
    let mut s = demo();
    let clip = title(&mut s);
    let track = caption_track(&mut s);
    let id = create_from_title(&mut s, clip);
    // colours that 0-255 cannot hold exactly, sizes and outlines outside the caption ranges
    s.execute("textStyle.update", json!({"id": id, "fill": [0.123, 0.9, 0.1, 1.0], "size": 2.0})).unwrap();
    let modified = |s: &Session| {
        let t = s.active_sequence().unwrap().caption_track(TrackId(track)).unwrap();
        crate::text_styles::caption_track_is_modified(&s.project, &t.style)
    };
    s.execute("textStyle.apply", json!({"id": id, "captionTrack": track})).unwrap();
    assert!(!modified(&s));
    s.execute("textStyle.update", json!({"id": id, "size": 70.0, "fill": [0.5, 0.25, 0.75, 1.0]})).unwrap();
    let t = s.active_sequence().unwrap().caption_track(TrackId(track)).unwrap();
    assert_eq!(t.style.size, 70.0);
    assert_eq!(t.style.color, [128, 64, 191, 255]);
    assert!(!modified(&s));
    // a real local edit still counts, including paragraph fields
    let seq = s.state.active_sequence.unwrap();
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().caption_track_mut(TrackId(track)).unwrap().style.align =
        filmcraft_project::CaptionAlign::Right;
    assert!(modified(&s));
}

#[test]
fn update_keeps_keyframes_on_untouched_params() {
    let mut s = demo();
    let clip = title(&mut s);
    let id = create_from_title(&mut s, clip);
    let effect = text_index(&s, clip);
    for (t, c) in [(0, "#ff0000"), (48000, "#0000ff")] {
        s.execute("effects.setParam", json!({"clip": clip, "effect": effect, "param": "fill_color", "value": c, "keyframe": true, "time": t})).unwrap();
    }
    let keys = |s: &Session| {
        let (_, it) = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap();
        it.effects[effect].param("fill_color").unwrap().keyframes.len()
    };
    assert_eq!(keys(&s), 2);
    s.execute("textStyle.update", json!({"id": id, "size": 90.0})).unwrap();
    assert_eq!(keys(&s), 2);
    let (own, _) = title_look(&s, clip);
    assert_eq!(own.size, Some(90.0));
}

#[test]
fn paragraph_override_marks_title_modified() {
    let mut s = demo();
    let clip = title(&mut s);
    create_from_title(&mut s, clip);
    let layer_modified = |s: &Session| {
        let (_, it) = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap();
        crate::text_styles::text_layer_is_modified(&s.project, &it.effects[text_index(s, clip)])
    };
    assert!(!layer_modified(&s));
    set(&mut s, clip, "tracking", json!(120.0));
    assert!(layer_modified(&s));
}

/// With a `layer`, apply changes only that text layer of the clip: another, hand-styled layer
/// keeps its look and stays unlinked.
#[test]
fn apply_with_layer_leaves_other_layers_alone() {
    let mut s = demo();
    let clip = title(&mut s);
    s.execute("graphics.newText", json!({"clip": clip, "text": "Second"})).unwrap();
    let style = s.execute("textStyle.create", json!({"name": "Big", "from": {"clip": clip, "layer": 0}})).unwrap()["id"].as_u64().unwrap();
    s.execute("textStyle.update", json!({"id": style, "size": 200})).unwrap();
    s.execute("textStyle.unlink", json!({"clip": clip})).unwrap();
    let layers = |s: &Session| {
        let (_, it) = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap();
        it.effects.iter().filter(|e| e.effect == TEXT_LAYER).cloned().collect::<Vec<_>>()
    };
    let before = layers(&s);
    assert_eq!(before.len(), 2);
    s.execute("textStyle.apply", json!({"id": style, "clip": clip, "layer": 1})).unwrap();
    let after = layers(&s);
    assert_eq!(after[0].params, before[0].params, "first layer untouched");
    assert!(after[0].layer.as_ref().and_then(|x| x.style).is_none(), "first layer stays unlinked");
    assert_eq!(after[1].layer.as_ref().and_then(|x| x.style), Some(TextStyleId(style)));
    assert_ne!(after[1].params, before[1].params, "second layer restyled");
}
