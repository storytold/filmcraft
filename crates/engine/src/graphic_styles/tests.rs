use serde_json::{Value, json};

use crate::Session;
use crate::media_test_util::tmp_dir;
use filmcraft_project::{ClipId, ParamValue, TrackItem};

fn demo(dir: &str) -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.prefs_path = Some(tmp_dir(dir).join("prefs.json"));
    s.execute("playhead.set", json!({"seconds": 600})).unwrap();
    s
}

fn clip_of(v: &Value) -> ClipId {
    ClipId(v["clip"].as_u64().unwrap())
}

fn layer(s: &Session, clip: ClipId, index: usize) -> filmcraft_project::EffectInstance {
    let item: TrackItem = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    let idx = filmcraft_project::graphic::layer_indices(&item.effects);
    item.effects[idx[index]].clone()
}

#[test]
fn styles_save_apply_list_and_remove() {
    let mut s = demo("gs-styles");
    let a = clip_of(&s.execute("graphics.newText", json!({"text": "Headline", "position": [200, 900], "size": 72})).unwrap());
    s.execute("graphics.set", json!({"clip": a.0, "layer": 0, "props": {"fill_color": "#ff8800", "font_style": "Bold", "tracking": 120}})).unwrap();
    let saved = s.execute("graphics.styles.save", json!({"clip": a.0, "name": "Warm Headline"})).unwrap();
    assert_eq!(saved["style"], "warm-headline");
    assert_eq!(saved["kind"], "text");
    let list = s.execute("graphics.styles.list", json!({})).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["params"]["fill_color"], "#ff8800");
    assert!(list[0]["params"].get("text").is_none(), "content is not part of a style");

    // apply on another clip's layer: style params change, content stays
    let b = clip_of(&s.execute("graphics.newText", json!({"text": "Second", "position": [300, 700]})).unwrap());
    let undo = s.history.undo.len();
    let r = s.execute("graphics.styles.apply", json!({"clip": b.0, "style": "Warm Headline"})).unwrap();
    assert!(r["applied"].as_u64().unwrap() >= 3, "{r}");
    assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
    let l = layer(&s, b, 0);
    assert_eq!(l.params["text"].value, ParamValue::Text("Second".into()));
    assert_eq!(l.params["size"].value, ParamValue::Float(72.0));
    assert_eq!(l.params["tracking"].value, ParamValue::Float(120.0));
    assert!(matches!(l.params["fill_color"].value, ParamValue::Color(c) if (c[0] - 1.0).abs() < 0.01 && (c[1] - 0.533).abs() < 0.01));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(layer(&s, b, 0).params["size"].value, ParamValue::Float(100.0));

    // wrong layer kind and unknown style are refused
    let shape = clip_of(&s.execute("graphics.newShape", json!({"shape": "rectangle"})).unwrap());
    assert!(s.execute("graphics.styles.apply", json!({"clip": shape.0, "style": "Warm Headline"})).is_err());
    assert!(s.execute("graphics.styles.apply", json!({"clip": b.0, "style": "Missing"})).is_err());

    // saving again under the same name updates the style; explicit params are validated
    s.execute("graphics.set", json!({"clip": b.0, "layer": 0, "props": {"size": 40}})).unwrap();
    s.execute("graphics.styles.save", json!({"clip": b.0, "name": "warm headline", "params": {"size": 40}})).unwrap();
    let list = s.execute("graphics.styles.list", json!({})).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1, "same name updates");
    assert_eq!(list[0]["params"]["size"], 40.0);
    assert!(list[0]["params"].get("fill_color").is_none(), "explicit params replace the captured set");
    assert!(s.execute("graphics.styles.save", json!({"clip": b.0, "name": "Bad", "params": {"text": "x"}})).is_err());
    assert!(s.execute("graphics.styles.save", json!({"clip": shape.0, "name": "Bad", "params": {"text": "x"}})).is_err());

    // remove
    s.execute("graphics.styles.remove", json!({"style": "Warm Headline"})).unwrap();
    assert!(s.execute("graphics.styles.list", json!({})).unwrap().as_array().unwrap().is_empty());
    assert!(s.execute("graphics.styles.remove", json!({"style": "Warm Headline"})).is_err());
}

#[test]
fn linked_palettes_follow_edits_and_unlink() {
    let mut s = demo("gs-palette");
    let a = clip_of(&s.execute("graphics.newText", json!({"text": "Title", "position": [200, 900]})).unwrap());
    let pal = s.execute("graphics.palettes.fromLayer", json!({"clip": a.0, "layer": 0, "name": "Brand"})).unwrap();
    assert_eq!(pal["id"], "brand");
    let links = layer(&s, a, 0).layer.as_ref().unwrap().palette_links.clone();
    assert_eq!(links["fill_color"].palette, "brand");
    assert_eq!(links["fill_color"].slot, "fill_color");

    // a second clip linked to the same slot follows palette edits
    let b = clip_of(&s.execute("graphics.newText", json!({"text": "Other", "position": [200, 400]})).unwrap());
    let linked =
        s.execute("graphics.palettes.link", json!({"clip": b.0, "layer": 0, "param": "fill_color", "palette": "Brand", "slot": "fill_color"})).unwrap();
    assert_eq!(linked["palette"], "brand");
    let undo = s.history.undo.len();
    let updated = s
        .execute(
            "graphics.palettes.save",
            json!({"palette": "brand", "colors": [
                {"id": "fill_color", "name": "Red", "color": "#ff0000"},
                {"id": "stroke_color", "name": "Black", "color": "#000000"},
            ]}),
        )
        .unwrap();
    assert_eq!(updated["colors"][0]["color"], "#ff0000");
    assert_eq!(s.history.undo.len(), undo + 1, "palette update is one undo step");
    for clip in [a, b] {
        let l = layer(&s, clip, 0);
        assert!(matches!(l.params["fill_color"].value, ParamValue::Color(c) if c[0] > 0.9 && c[1] < 0.1), "{clip:?}");
    }

    // linking an invalid property or unknown palette is refused
    assert!(s.execute("graphics.palettes.link", json!({"clip": b.0, "param": "text", "palette": "brand", "slot": "fill_color"})).is_err());
    assert!(s.execute("graphics.palettes.link", json!({"clip": b.0, "param": "fill_color", "palette": "brand", "slot": "nope"})).is_err());
    assert!(s.execute("graphics.palettes.link", json!({"clip": b.0, "param": "fill_color", "palette": "Missing", "slot": "x"})).is_err());

    // unlinking leaves the last colour on the layer; a later palette edit no longer changes it
    s.execute("graphics.palettes.link", json!({"clip": b.0, "layer": 0, "param": "fill_color"})).unwrap();
    assert!(layer(&s, b, 0).layer.as_ref().is_none_or(|x| x.palette_links.is_empty()));
    assert!(matches!(layer(&s, b, 0).params["fill_color"].value, ParamValue::Color(c) if c[0] > 0.9 && c[1] < 0.1));
    s.execute("graphics.palettes.save", json!({"palette": "brand", "colors": [{"id": "fill_color", "name": "Green", "color": "#00ff00"}]})).unwrap();
    assert!(matches!(layer(&s, b, 0).params["fill_color"].value, ParamValue::Color(c) if c[0] > 0.9));
    assert!(matches!(layer(&s, a, 0).params["fill_color"].value, ParamValue::Color(c) if c[1] > 0.9));
}

#[test]
fn styles_clear_palette_links_and_removed_palettes_unlink() {
    let mut s = demo("gs-palette-remove");
    let a = clip_of(&s.execute("graphics.newText", json!({"text": "Title", "position": [200, 900]})).unwrap());
    let b = clip_of(&s.execute("graphics.newText", json!({"text": "Other", "position": [200, 400]})).unwrap());
    s.execute("graphics.palettes.fromLayer", json!({"clip": a.0, "layer": 0, "name": "Brand"})).unwrap();
    s.execute("graphics.palettes.link", json!({"clip": b.0, "layer": 0, "param": "fill_color", "palette": "brand", "slot": "fill_color"})).unwrap();
    // apply a style clears links on the parameters it sets
    s.execute("graphics.styles.save", json!({"clip": b.0, "name": "Linked", "params": {"fill_color": "#0000ff"}})).unwrap();
    s.execute("graphics.styles.apply", json!({"clip": b.0, "layer": 0, "style": "Linked"})).unwrap();
    assert!(layer(&s, b, 0).layer.as_ref().is_none_or(|x| x.palette_links.is_empty()));
    assert!(matches!(layer(&s, b, 0).params["fill_color"].value, ParamValue::Color(c) if c[2] > 0.9 && c[0] < 0.1));
    // removing the palette clears links and keeps colours
    s.execute("graphics.palettes.save", json!({"palette": "brand", "colors": [{"id": "fill_color", "name": "Green", "color": "#00ff00"}]})).unwrap();
    s.execute("graphics.palettes.remove", json!({"palette": "brand"})).unwrap();
    assert!(s.execute("graphics.palettes.list", json!({})).unwrap().as_array().unwrap().is_empty());
    assert!(layer(&s, a, 0).layer.as_ref().is_none_or(|x| x.palette_links.is_empty()));
    assert!(matches!(layer(&s, a, 0).params["fill_color"].value, ParamValue::Color(c) if c[1] > 0.9));
}

#[test]
fn styles_palettes_and_links_survive_save_and_reopen() {
    let mut s = demo("gs-roundtrip");
    let clip = clip_of(&s.execute("graphics.newText", json!({"text": "Saved", "position": [200, 900]})).unwrap());
    s.execute("graphics.styles.save", json!({"clip": clip.0, "name": "Hero Style", "params": {"fill_color": "#123456"}})).unwrap();
    s.execute("graphics.palettes.fromLayer", json!({"clip": clip.0, "layer": 0, "name": "Brand"})).unwrap();
    let path = tmp_dir("gs-roundtrip-save").join("styles.fcproj");
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    assert!(reopened.execute("graphics.styles.list", json!({})).unwrap()[0]["params"]["fill_color"] == "#123456");
    assert_eq!(reopened.execute("graphics.palettes.list", json!({})).unwrap()[0]["name"], "Brand");
    let it = reopened.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    let idx = filmcraft_project::graphic::layer_indices(&it.effects);
    assert_eq!(it.effects[idx[0]].layer.as_ref().unwrap().palette_links["fill_color"].palette, "brand");
}

#[test]
fn styles_and_palettes_apply_to_several_layers_in_one_step() {
    let mut s = demo("gs-multi");
    let a = clip_of(&s.execute("graphics.newText", json!({"text": "One", "position": [200, 900]})).unwrap());
    let second = s.execute("graphics.newText", json!({"clip": a.0, "text": "Two", "position": [300, 700]})).unwrap();
    assert_eq!(second["layer"], 1);
    s.execute("graphics.set", json!({"clip": a.0, "layer": 0, "props": {"size": 55}})).unwrap();
    s.execute("graphics.styles.save", json!({"clip": a.0, "name": "Multi", "params": {"fill_color": "#00ff00", "size": 44}})).unwrap();

    let undo = s.history.undo.len();
    let applied = s.execute("graphics.styles.apply", json!({"clip": a.0, "layers": [0, 1], "style": "Multi"})).unwrap();
    assert_eq!(applied["layers"], json!([0, 1]), "{applied}");
    assert_eq!(applied["applied"], json!(4));
    assert_eq!(s.history.undo.len(), undo + 1, "all layers apply in one undo step");
    for (i, text) in ["One", "Two"].into_iter().enumerate() {
        let l = layer(&s, a, i);
        assert_eq!(l.params["text"].value, ParamValue::Text(text.into()));
        assert_eq!(l.params["size"].value, ParamValue::Float(44.0));
        assert!(matches!(l.params["fill_color"].value, ParamValue::Color(c) if c[1] > 0.9 && c[0] < 0.1), "layer {i}");
    }
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(layer(&s, a, 0).params["size"].value, ParamValue::Float(55.0), "first layer restored");
    assert_eq!(layer(&s, a, 1).params["size"].value, ParamValue::Float(100.0), "second layer restored");

    // A mixed-kind selection is refused before any layer changes.
    let shape = s.execute("graphics.newShape", json!({"clip": a.0, "shape": "rectangle"})).unwrap();
    assert_eq!(shape["layer"], 2);
    assert!(s.execute("graphics.styles.apply", json!({"clip": a.0, "layers": [0, 2], "style": "Multi"})).is_err());
    assert_eq!(layer(&s, a, 0).params["size"].value, ParamValue::Float(55.0), "nothing applied on refusal");
    assert_eq!(layer(&s, a, 1).params["size"].value, ParamValue::Float(100.0));

    // Link both text layers to one palette slot in a single undo step; palette edits update both.
    let pal = s.execute("graphics.palettes.fromLayer", json!({"clip": a.0, "layer": 0, "name": "Multi Brand"})).unwrap();
    let undo = s.history.undo.len();
    let linked = s
        .execute("graphics.palettes.link", json!({"clip": a.0, "layers": [0, 1], "param": "fill_color", "palette": "Multi Brand", "slot": "fill_color"}))
        .unwrap();
    assert_eq!(linked["layers"], json!([0, 1]), "{linked}");
    assert_eq!(s.history.undo.len(), undo + 1, "all links are one undo step");
    for i in [0, 1] {
        let links = layer(&s, a, i).layer.as_ref().unwrap().palette_links.clone();
        assert_eq!(links["fill_color"].palette, pal["id"]);
    }
    let colors = json!([{"id": "fill_color", "name": pal["colors"][0]["name"], "color": "#0000ff"}]);
    s.execute("graphics.palettes.save", json!({"palette": "Multi Brand", "colors": colors})).unwrap();
    for i in [0, 1] {
        assert!(matches!(layer(&s, a, i).params["fill_color"].value, ParamValue::Color(c) if c[2] > 0.9 && c[0] < 0.1), "layer {i}");
    }
    // An invalid layer refuses the whole link and leaves every layer as it was.
    assert!(
        s.execute("graphics.palettes.link", json!({"clip": a.0, "layers": [0, 99], "param": "fill_color", "palette": "Multi Brand", "slot": "fill_color"}))
            .is_err()
    );
    assert!(
        s.execute("graphics.palettes.link", json!({"clip": a.0, "layers": [0, 1], "param": "text", "palette": "Multi Brand", "slot": "fill_color"})).is_err()
    );
}

#[test]
fn palette_save_validates_new_and_updated_palettes() {
    let mut s = demo("gs-palette-validation");
    let p = s.execute("graphics.palettes.save", json!({"name": "Brand", "colors": [{"name": "Ink", "color": "#112233"}]})).unwrap();
    assert_eq!(p["id"], "brand");
    assert_eq!(p["colors"][0]["id"], "ink");
    // invalid colours, duplicate ids, empty palettes are refused without changes
    for colors in [json!([{"id": "a", "color": "red"}]), json!([{"id": "a", "color": "#000000"}, {"id": "a", "color": "#ffffff"}]), json!([])] {
        assert!(s.execute("graphics.palettes.save", json!({"palette": "brand", "colors": colors})).is_err());
    }
    assert_eq!(s.execute("graphics.palettes.list", json!({})).unwrap()[0]["colors"][0]["color"], "#112233");
    assert!(s.execute("graphics.palettes.save", json!({"colors": [{"id": "a", "color": "#000000"}]})).is_err());
}
