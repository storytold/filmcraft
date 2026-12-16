//! Graphics UI, driven headless through the control channel (like `scripted.rs`): the Type tool
//! creates a text layer on the Program monitor, typing and keys edit it, the Properties panel's
//! controls style it, the Selection tool moves it.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the test also renders the UI with wgpu (works without a
//! window or an unlocked screen) and writes PNGs there for review.

use crate::support::{Drive, Launch, builder, demo_session, driver, reveal_in_panel, save_shot, shots_dir, with_shots};
use egui::accesskit::{Live, Role};
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_shots(builder()))
    }
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.expect_rect(id)
    }
    /// Scrolls the panel that holds element `id` until the element sits in the panel's upper part,
    /// where the user sees it: next's dock gives a panel a shorter body than the old dock did.
    /// Stops when the element no longer moves (the panel is at the end of its content).
    fn reveal(&mut self, id: &str) {
        reveal_in_panel(self, id);
    }
    fn shot(&mut self, name: &str) {
        save_shot(self, 8, &format!("{name}.png"));
    }
}

#[test]
fn type_tool_edit_style_and_move() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.exec("playhead.set", json!({"seconds": 2}));
    d.ok("ui.set", json!({"tool": "Type"}));
    d.frames(3);
    let pic = d.rect("program.picture");
    let (px, py) = (pic[0] + pic[2] * 0.2, pic[1] + pic[3] * 0.35);
    d.ok("ui.click", json!({"x": px, "y": py}));
    d.ok("ui.type", json!({"text": "Night Drive"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.ok("ui.type", json!({"text": "through the city"}));
    let list = d.exec("graphics.list", json!({}));
    assert_eq!(list["layers"][0]["text"], "Night Drive\nthrough the city", "{list}");
    // caret editing: Backspace ×4, select the word "Drive" with Shift+arrows… then retype
    for _ in 0..4 {
        d.ok("ui.key", json!({"key": "Backspace"}));
    }
    d.ok("ui.type", json!({"text": "town"}));
    d.ok("ui.key", json!({"key": "ArrowUp"}));
    d.ok("ui.key", json!({"key": "End"}));
    for _ in 0..5 {
        d.ok("ui.key", json!({"key": "Shift+ArrowLeft"}));
    }
    d.ok("ui.type", json!({"text": "Ride"}));
    let list = d.exec("graphics.list", json!({}));
    assert_eq!(list["layers"][0]["text"], "Night Ride\nthrough the town", "{list}");
    // one undo step for the whole typing session (after "New Graphic")
    let hist = d.exec("history.list", json!({}));
    let undo: Vec<&str> = hist["undo"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(&undo[undo.len() - 2..], ["New Graphic", "Edit Text"], "{undo:?}");
    d.shot("type-tool-editing");

    // style through the Properties panel controls
    d.ok("ui.key", json!({"key": "Escape"}));
    d.ok("ui.set", json!({"tool": "Selection"}));
    d.ok("ui.click", json!({"id": "graphics.prop.faux_bold"}));
    d.ok("ui.click", json!({"id": "graphics.prop.align.1"}));
    d.ok("ui.click", json!({"id": "graphics.prop.stroke"}));
    d.ok("ui.click", json!({"id": "graphics.prop.shadow"}));
    let clip = list["clip"].as_u64().unwrap();
    d.exec("graphics.set", json!({"clip": clip, "props": {"font_style": "Bold", "fill_color": "#ffd23f", "size": 120}}));
    let seq = d.exec("sequence.inspect", json!({}));
    let s = seq.to_string();
    assert!(s.contains("graphic_text"), "graphic layer in the sequence");
    let list2 = d.exec("graphics.list", json!({"clip": clip}));
    let q0 = list2["layers"][0]["quad"][0][0].as_f64().unwrap();
    // selection-tool drag moves the layer
    let lr = d.rect(&format!("program.layer.{clip}.0"));
    let pic = d.rect("program.picture");
    // a point on the layer that is inside the picture
    let x0 = lr[0].max(pic[0]);
    let x1 = (lr[0] + lr[2]).min(pic[0] + pic[2]);
    let (cx, cy) = ((x0 + x1) / 2.0, lr[1] + lr[3] * 0.3);
    let from = json!({"x": cx, "y": cy});
    let to = json!({"x": cx + 60.0, "y": cy + 20.0});
    d.ok("ui.drag", json!({"from": from, "to": to, "steps": 6}));
    let list3 = d.exec("graphics.list", json!({"clip": clip}));
    let q1 = list3["layers"][0]["quad"][0][0].as_f64().unwrap();
    assert!(q1 > q0 + 20.0, "moved right: {q0} → {q1}");
    d.shot("properties-styled");

    // shapes: rectangle tool drag
    d.ok("ui.set", json!({"tool": "Rectangle"}));
    let pic = d.rect("program.picture");
    d.ok("ui.drag", json!({"from": {"x": pic[0] + pic[2] * 0.15, "y": pic[1] + pic[3] * 0.75}, "to": {"x": pic[0] + pic[2] * 0.85, "y": pic[1] + pic[3] * 0.9}, "steps": 5}));
    let list4 = d.exec("graphics.list", json!({"clip": clip}));
    assert_eq!(list4["layers"].as_array().unwrap().len(), 2, "{list4}");
    assert_eq!(list4["layers"][1]["kind"], "Rectangle");
    d.exec("graphics.arrangeLayer", json!({"clip": clip, "layer": 1, "to": "back"}));
    d.ok("ui.set", json!({"tool": "Selection"}));
    d.shot("shape-layer");
}

/// Properties-panel choice and stroke-width accessible names follow the interface language, while
/// the automation ids and the values shown stay those of the property.
#[test]
fn choice_and_stroke_width_accessible_names_follow_language() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let clip = d.exec("graphics.newShape", json!({"shape": "rectangle", "position": [800, 500], "size": [500, 300]}))["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);

    assert_eq!(d.harness.get_by_role_and_label(Role::ComboBox, "Shape").value().as_deref(), Some("Rectangle"));

    d.exec("prefs.set", json!({"key": "general.interfaceLanguage", "value": "es"}));
    d.frames(4);
    let es = filmcraft_ui_egui::i18n::Language::Es;
    for (label, value) in [("Shape", "Rectangle"), ("Fill Type", "Solid"), ("Stroke Type", "Outer"), ("Stroke 2 Type", "Outer")] {
        assert_eq!(
            d.harness.get_by_role_and_label(Role::ComboBox, es.tr(label)).value().as_deref(),
            Some(es.tr(value)),
            "{label} keeps its translated name and selected value"
        );
    }

    // The widget still writes the property it names, and its automation id does not change.
    d.exec("graphics.set", json!({"clip": clip, "layer": 0, "props": {"shape": "ellipse", "stroke2_type": "center"}}));
    d.frames(4);
    assert_eq!(d.harness.get_by_role_and_label(Role::ComboBox, es.tr("Shape")).value().as_deref(), Some(es.tr("Ellipse")));
    assert_eq!(d.harness.get_by_role_and_label(Role::ComboBox, es.tr("Stroke 2 Type")).value().as_deref(), Some(es.tr("Center")));
    let ids: Vec<String> =
        d.ok("ui.elements", json!({"prefix": "graphics.prop."})).as_array().unwrap().iter().filter_map(|e| e["id"].as_str().map(str::to_string)).collect();
    for id in ["graphics.prop.shape", "graphics.prop.fill_kind", "graphics.prop.stroke_type", "graphics.prop.stroke2_type"] {
        assert!(ids.iter().any(|i| i == id), "{id} is still registered: {ids:?}");
    }

    // Each stroke width opens its editor under the complete translated catalog entry, not an
    // English " width" suffix appended to a translated label.
    for _ in 0..20 {
        if d.rect("graphics.prop.stroke_width")[1] < 900.0 {
            break;
        }
        d.ok("ui.scroll", json!({"id": "graphics.prop.shape", "dy": -200.0}));
        d.frames(2);
    }
    d.ok("ui.click", json!({"id": "graphics.prop.stroke_width"}));
    d.frames(3);
    assert_eq!(
        d.harness.get_by_role_and_label(Role::TextInput, es.tr("Stroke Width")).value().as_deref(),
        Some("4.0"),
        "the first stroke width editor has the translated label"
    );
    d.ok("ui.click", json!({"id": "graphics.prop.stroke2_width"}));
    d.frames(3);
    assert_eq!(
        d.harness.get_by_role_and_label(Role::TextInput, es.tr("Stroke 2 Width")).value().as_deref(),
        Some("10.0"),
        "the second stroke width editor has its own translated label"
    );
    filmcraft_ui_egui::i18n::set_current(filmcraft_ui_egui::i18n::Language::En);
}

/// Effect Controls' Text parameter (graphic layers' Source Text / name / font fields) names its
/// text editor with the translated parameter label, like the boolean and choice arms.
#[test]
fn effect_controls_text_accessible_name_follows_language() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let clip = d.exec("graphics.newText", json!({"text": "Night Drive"}))["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.ok("ui.panel.show", json!({"panel": "Effect Controls"}));
    d.frames(4);

    d.exec("prefs.set", json!({"key": "general.interfaceLanguage", "value": "es"}));
    d.frames(4);
    let es = filmcraft_ui_egui::i18n::Language::Es;
    assert_eq!(
        d.harness.get_by_role_and_label(Role::TextInput, es.tr("Source Text")).value().as_deref(),
        Some("Night Drive"),
        "the translated accessible name and the same value"
    );
    let elements = d.ok("ui.elements", json!({"prefix": "effectControls.text."}));
    assert!(
        elements.as_array().unwrap().iter().any(|e| e["id"].as_str().is_some_and(|id| id.ends_with(".text"))),
        "the Source Text automation id is unchanged: {elements}"
    );
    filmcraft_ui_egui::i18n::set_current(filmcraft_ui_egui::i18n::Language::En);
}

/// The value of `param` on the text layer of graphic clip `clip`, at its first frame.
fn text_param(d: &mut Driver, clip: u64, param: &str) -> Option<filmcraft_project::ParamValue> {
    let s = &d.harness.state().session;
    let (_, it) = s.active_sequence()?.find_item(filmcraft_project::ClipId(clip))?;
    let e = it.effects.iter().find(|e| e.effect == "graphic_text")?;
    Some(e.param(param)?.value_at(filmcraft_time::Tick::ZERO))
}

/// A drag of a property in the Properties panel is one undo step, so one Cmd+Z restores the
/// original value (a drag was committing one undo step per frame, so undo only stepped back one
/// frame's worth; the shadow color picker showed it as "sometimes undo works, sometimes not").
#[test]
fn a_property_drag_is_one_undo_step() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let r = d.exec("graphics.newText", json!({"text": "Title"}));
    let clip = r["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    // the layer's Opacity number (visible in the Align and Transform section)
    d.exec("graphics.set", json!({"clip": clip, "layer": 0, "props": {"opacity": 50}}));
    d.frames(2);
    let opacity = |d: &mut Driver| -> f64 { text_param(d, clip, "opacity").and_then(|v| v.as_f64()).unwrap() };
    let before = opacity(&mut d);
    let undo0 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    // drag the Opacity number to the left: several move frames, one undo step
    let n = d.rect("graphics.prop.opacity");
    let (cx, cy) = (n[0] + n[2] / 2.0, n[1] + n[3] / 2.0);
    d.ok("ui.drag", json!({"from": {"x": cx, "y": cy}, "to": {"x": cx - 60.0, "y": cy}, "steps": 6}));
    d.frames(4);
    let after = opacity(&mut d);
    assert!(after < before - 5.0, "the drag changed the opacity: {before} -> {after}");
    let undo1 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    assert_eq!(undo1, undo0 + 1, "a property drag is one undo step");
    d.exec("edit.undo", json!({}));
    assert_eq!(opacity(&mut d), before, "one undo restores the original value");
}

/// The shadow color picker popup: a drag in the 2D picker is one undo step, so one Cmd+Z
/// restores the original color (a drag was committing one undo step per frame, so undo only
/// stepped back one frame's worth — the reported "sometimes undo works, sometimes not").
#[test]
fn shadow_color_drag_is_one_undo_step() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let r = d.exec("graphics.newText", json!({"text": "Title"}));
    let clip = r["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    let color = |d: &mut Driver| text_param(d, clip, "shadow_color").and_then(|v| v.as_color());
    // scroll the properties panel so the shadow row is visible, then open the picker
    d.ok("ui.scroll", json!({"x": 1400.0, "y": 500.0, "dx": 0.0, "dy": -400.0}));
    d.frames(3);
    let sw = d.rect("graphics.prop.shadow_color");
    d.ok("ui.click", json!({"x": sw[0] + sw[2] / 2.0, "y": sw[1] + sw[3] / 2.0}));
    d.frames(3);
    // the popup flips above the swatch (it does not fit below); find a point in its 2D picker
    let undo0 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    let mut hit = None;
    for (dx, dy) in [(30.0, 30.0), (150.0, 30.0), (30.0, 150.0), (150.0, 150.0)] {
        let (px, py) = (sw[0] + dx, sw[1] - dy);
        let before = color(&mut d);
        d.ok("ui.drag", json!({"from": {"x": px, "y": py}, "to": {"x": px + 60.0, "y": py + 40.0}, "steps": 4}));
        d.frames(3);
        let after = color(&mut d);
        if after != before {
            hit = Some((before, after));
            break;
        }
    }
    let (before, after) = hit.expect("no drag point hit the color picker");
    assert_ne!(after, before, "the drag changed the shadow color");
    let undo1 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    assert_eq!(undo1, undo0 + 1, "a color drag is one undo step");
    d.exec("edit.undo", json!({}));
    assert_eq!(color(&mut d), before, "one undo restores the original color");
}

/// Both stroke rows keep the character range when changing colour, width and enablement.
#[test]
fn stroke_colour_pickers_edit_only_the_type_tool_selection() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics", "tool": "Type"}));
    d.exec("playhead.set", json!({"seconds": 2}));
    let p = d.rect("program.picture");
    d.ok("ui.click", json!({"x": p[0] + p[2] * 0.2, "y": p[1] + p[3] * 0.4}));
    d.ok("ui.type", json!({"text": "1234"}));
    let clip = d.exec("graphics.list", json!({}))["clip"].as_u64().unwrap();
    d.exec(
        "graphics.set",
        json!({"clip": clip, "props": {
            "size": 180, "stroke": true, "stroke_color": "#0000ff", "stroke_width": 8,
            "stroke2": true, "stroke2_color": "#00ff00", "stroke2_width": 16
        }}),
    );
    d.ok("ui.key", json!({"key": "Home"}));
    for _ in 0..2 {
        d.ok("ui.key", json!({"key": "Shift+ArrowRight"}));
    }
    d.ok("ui.scroll", json!({"x": 1400.0, "y": 500.0, "dy": -400.0}));
    d.frames(3);
    for (id, key) in [("stroke_color", "strokeColor"), ("stroke2_color", "stroke2Color")] {
        let layer_before = text_param(&mut d, clip, id);
        let styles = |d: &mut Driver| d.exec("graphics.list", json!({"clip": clip}))["layers"][0]["styles"].clone();
        let before = styles(&mut d);
        let undo0 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
        d.ok("ui.click", json!({"id": format!("graphics.prop.{id}")}));
        d.frames(3);
        let red = d.harness.get_by_role_and_label(Role::SpinButton, "R").rect().center();
        d.ok("ui.drag", json!({"from": {"x": red.x, "y": red.y}, "to": {"x": red.x + 120.0, "y": red.y}, "steps": 4}));
        d.frames(3);
        let after = styles(&mut d);
        assert_ne!(after[0][key], before[0][key], "the {id} picker edits the selected characters");
        assert_eq!((after[0]["start"].as_u64(), after[0]["end"].as_u64()), (Some(0), Some(2)));
        assert_eq!(text_param(&mut d, clip, id), layer_before, "unselected text inherits the original colour");
        assert_eq!(d.exec("history.list", json!({}))["undo"].as_array().unwrap().len(), undo0 + 1);
        d.ok("ui.click", json!({"id": format!("graphics.prop.{id}")}));
        d.exec("edit.undo", json!({}));
        assert_eq!(styles(&mut d), before);
        d.exec("edit.redo", json!({}));
        assert_eq!(styles(&mut d), after);
    }
    for (id, key) in [("stroke_width", "strokeWidth"), ("stroke2_width", "stroke2Width")] {
        let inherited = text_param(&mut d, clip, id);
        let before = d.exec("graphics.list", json!({"clip": clip}))["layers"][0]["styles"].clone();
        let undo0 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
        let r = d.rect(&format!("graphics.prop.{id}"));
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + 80.0, "y": y}, "steps": 6}));
        d.frames(3);
        let after = d.exec("graphics.list", json!({"clip": clip}))["layers"][0]["styles"].clone();
        assert!(after[0][key].as_f64().unwrap() > inherited.as_ref().and_then(|v| v.as_f64()).unwrap() + 1.0);
        assert_eq!((after[0]["start"].as_u64(), after[0]["end"].as_u64()), (Some(0), Some(2)));
        assert_eq!(text_param(&mut d, clip, id), inherited, "the other characters keep the layer width");
        assert_eq!(d.exec("history.list", json!({}))["undo"].as_array().unwrap().len(), undo0 + 1);
        d.exec("edit.undo", json!({}));
        assert_eq!(d.exec("graphics.list", json!({"clip": clip}))["layers"][0]["styles"], before);
        d.exec("edit.redo", json!({}));
        assert_eq!(d.exec("graphics.list", json!({"clip": clip}))["layers"][0]["styles"], after);
    }
    for id in ["stroke", "stroke2"] {
        let inherited = text_param(&mut d, clip, id);
        for enabled in [false, true] {
            d.ok("ui.click", json!({"id": format!("graphics.prop.{id}")}));
            let styles = d.exec("graphics.list", json!({"clip": clip}))["layers"][0]["styles"].clone();
            assert_eq!(styles[0][id].as_bool(), Some(enabled));
            assert_eq!(text_param(&mut d, clip, id), inherited);
        }
    }
    d.exec(
        "graphics.setCharStyle",
        json!({"clip": clip, "start": 0, "end": 2, "style": {"strokeColor": "#ff0000", "strokeWidth": 12, "stroke2Color": "#ffff00", "stroke2Width": 32}}),
    );
    // Wait for background rendering before the optional screenshot. The colour and undo
    // assertions above do not need a finished monitor frame when this runs headless in the suite.
    if shots_dir().is_some() {
        let revision = d.harness.state().session.revision;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while d.harness.state().program_picture().is_none_or(|k| k.revision != revision) && std::time::Instant::now() < deadline {
            d.frames(1);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(d.harness.state().program_picture().is_some_and(|k| k.revision == revision), "the preview displays the edited stroke colours");
    }
    d.shot("per-character-stroke-colours");
}

/// With a Type-tool selection the Style buttons show and toggle the selected characters' style,
/// not the layer's: a second click turns Faux Bold (or All Caps, or Small Caps) off again.
#[test]
fn style_buttons_toggle_the_selected_characters() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace":"Captions and Graphics","tool":"Type"}));
    d.exec("playhead.set", json!({"seconds":2}));
    d.frames(3);
    let p = d.rect("program.picture");
    d.ok("ui.click", json!({"x":p[0]+p[2]*0.2,"y":p[1]+p[3]*0.35}));
    d.ok("ui.type", json!({"text":"Night Drive"}));
    for _ in 0..5 {
        d.ok("ui.key", json!({"key":"Shift+ArrowLeft"}));
    }
    d.frames(3);
    let styles = |d: &mut Driver| d.exec("graphics.list", json!({}))["layers"][0]["styles"].clone();
    for (id, key, on, off) in
        [("faux_bold", "fauxBold", json!(true), json!(false)), ("all_caps", "caps", json!(1), json!(0)), ("small_caps", "caps", json!(2), json!(0))]
    {
        d.reveal(&format!("graphics.prop.{id}"));
        d.ok("ui.click", json!({"id": format!("graphics.prop.{id}")}));
        d.frames(3);
        assert_eq!(styles(&mut d)[0][key], on, "first click styles the selection: {}", styles(&mut d));
        d.ok("ui.click", json!({"id": format!("graphics.prop.{id}")}));
        d.frames(3);
        let st = styles(&mut d);
        assert_eq!((st[0]["start"].clone(), st[0]["end"].clone(), st[0][key].clone()), (json!(6), json!(11), off), "second click unstyles it: {st}");
    }
}

/// A selection whose characters mix a style shows its button off (on only when every selected
/// character has it), so a click styles all of them; reading the first character alone showed it
/// on, and the click unstyled the characters that had it. The same for the caps buttons, which
/// are both off when the selection mixes caps modes.
#[test]
fn style_button_on_a_mixed_selection_styles_all_of_it() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace":"Captions and Graphics","tool":"Type"}));
    d.exec("playhead.set", json!({"seconds":2}));
    d.frames(3);
    let p = d.rect("program.picture");
    d.ok("ui.click", json!({"x":p[0]+p[2]*0.2,"y":p[1]+p[3]*0.35}));
    d.ok("ui.type", json!({"text":"Night Drive"}));
    for _ in 0..5 {
        d.ok("ui.key", json!({"key":"ArrowLeft"}));
    }
    for _ in 0..2 {
        d.ok("ui.key", json!({"key":"Shift+ArrowRight"}));
    }
    d.frames(3);
    let styles = |d: &mut Driver| d.exec("graphics.list", json!({}))["layers"][0]["styles"].clone();
    d.reveal("graphics.prop.faux_bold");
    d.ok("ui.click", json!({"id":"graphics.prop.faux_bold"}));
    d.frames(3);
    let st = styles(&mut d);
    assert_eq!((st[0]["start"].clone(), st[0]["end"].clone(), st[0]["fauxBold"].clone()), (json!(6), json!(8), json!(true)), "\"Dr\" is bold: {st}");
    d.reveal("graphics.prop.all_caps");
    d.ok("ui.click", json!({"id":"graphics.prop.all_caps"}));
    d.frames(3);
    let st = styles(&mut d);
    assert_eq!((st[0]["start"].clone(), st[0]["end"].clone(), st[0]["caps"].clone()), (json!(6), json!(8), json!(1)), "\"Dr\" is All Caps: {st}");
    for _ in 0..3 {
        d.ok("ui.key", json!({"key":"Shift+ArrowRight"}));
    }
    d.frames(3);
    // the runs over "Drive" (6..11, contiguous), as (start, end, value of `key`)
    let runs = |st: &serde_json::Value, key: &str| -> Vec<(u64, u64, serde_json::Value)> {
        let runs: Vec<_> =
            st.as_array().into_iter().flatten().map(|r| (r["start"].as_u64().unwrap_or(0), r["end"].as_u64().unwrap_or(0), r[key].clone())).collect();
        assert_eq!(runs.first().map(|r| r.0), Some(6), "{st}");
        assert_eq!(runs.last().map(|r| r.1), Some(11), "{st}");
        assert!(runs.windows(2).all(|w| w[0].1 == w[1].0), "{st}");
        runs
    };
    d.reveal("graphics.prop.faux_bold");
    d.ok("ui.click", json!({"id":"graphics.prop.faux_bold"}));
    d.frames(3);
    let st = styles(&mut d);
    assert!(runs(&st, "fauxBold").iter().all(|r| r.2 == json!(true)), "the click bolds all of \"Drive\": {st}");
    // "Dr" is All Caps, "ive" is not: both caps buttons are off, so a click makes it all All Caps
    d.reveal("graphics.prop.all_caps");
    d.ok("ui.click", json!({"id":"graphics.prop.all_caps"}));
    d.frames(3);
    let st = styles(&mut d);
    assert!(runs(&st, "caps").iter().all(|r| r.2 == json!(1)), "the click makes all of \"Drive\" All Caps: {st}");
    assert!(runs(&st, "fauxBold").iter().all(|r| r.2 == json!(true)), "and keeps it bold: {st}");
}

/// Without a Type-tool selection the Style buttons show and toggle the layer's style: an unstyled
/// layer's buttons are off, so a click turns the style on (an empty selection counted as "every
/// selected character has it", so the click wrote `false`).
#[test]
fn style_buttons_toggle_the_layer_without_a_selection() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let r = d.exec("graphics.newText", json!({"text": "Title"}));
    let clip = r["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    for id in ["faux_bold", "faux_italic", "underline", "strikethrough"] {
        let on = |d: &mut Driver| text_param(d, clip, id).and_then(|v| v.as_bool()).unwrap_or(false);
        // near the button's left edge: in the test window the panel's scrollbar covers the
        // middle of the last button of the row
        let click = |d: &mut Driver| {
            d.reveal(&format!("graphics.prop.{id}"));
            let b = d.rect(&format!("graphics.prop.{id}"));
            d.ok("ui.click", json!({"x": b[0] + 4.0, "y": b[1] + b[3] / 2.0}));
            d.frames(3);
        };
        assert!(!on(&mut d), "{id} starts off");
        click(&mut d);
        assert!(on(&mut d), "first click turns {id} on");
        click(&mut d);
        assert!(!on(&mut d), "second click turns {id} off");
    }
}

/// Character ranges use setCharStyle, but must share the same one-gesture undo rule as a layer.
#[test]
fn selected_character_size_drag_is_one_undo_step() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace":"Captions and Graphics","tool":"Type"}));
    d.exec("playhead.set", json!({"seconds":2}));
    d.frames(3);
    let p = d.rect("program.picture");
    d.ok("ui.click", json!({"x":p[0]+p[2]*0.2,"y":p[1]+p[3]*0.35}));
    d.ok("ui.type", json!({"text":"Undo drag test"}));
    d.ok("ui.key", json!({"key":"Cmd+A"}));
    d.frames(3);
    let before = d.harness.state().session.project.clone();
    let n = d.harness.state().session.history.undo.len();
    let r = d.rect("graphics.prop.size");
    d.ok("ui.drag", json!({"from":{"x":r[0]+r[2]/2.0,"y":r[1]+r[3]/2.0},"to":{"x":r[0]+r[2]/2.0+80.0,"y":r[1]+r[3]/2.0},"steps":8}));
    d.frames(3);
    assert_eq!(d.harness.state().session.history.undo.len(), n + 1);
    let after = d.harness.state().session.project.clone();
    assert_ne!(*after, *before);
    d.exec("edit.undo", json!({}));
    assert_eq!(*d.harness.state().session.project, *before);
    d.exec("edit.redo", json!({}));
    assert_eq!(*d.harness.state().session.project, *after);
}

/// The Properties panel's stopwatches animate a layer property (#2358): Tracking (letter
/// spacing) gets keyframes from the Essential Graphics panel itself, a change at another time
/// adds a keyframe there instead of changing the value everywhere, and the stopwatch turns
/// keyframing off again.
#[test]
fn the_tracking_stopwatch_animates_letter_spacing() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.exec("playhead.set", json!({"seconds": 0.0}));
    let r = d.exec("graphics.newText", json!({"text": "Title", "seconds": 4}));
    let clip = r["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    for _ in 0..20 {
        if d.rect("graphics.prop.tracking")[1] < 800.0 {
            break;
        }
        d.ok("ui.scroll", json!({"id": "graphics.prop.scale", "dy": -200.0}));
        d.frames(2);
    }
    let keys = |d: &mut Driver| -> Vec<(i64, f64)> {
        let s = &d.harness.state().session;
        let (_, it) = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap();
        let e = it.effects.iter().find(|e| e.effect == "graphic_text").unwrap();
        e.params.get("tracking").map(|p| p.keyframes.iter().map(|k| (k.time.0, k.value.as_f64().unwrap())).collect()).unwrap_or_default()
    };
    assert!(keys(&mut d).is_empty());
    d.ok("ui.click", json!({"id": "graphics.prop.tracking.stopwatch"}));
    d.frames(2);
    assert_eq!(keys(&mut d).len(), 1, "the stopwatch sets a keyframe at the playhead");
    // two seconds later, drag the Tracking number: a second keyframe, the first stays
    d.exec("playhead.set", json!({"seconds": 2.0}));
    d.frames(2);
    let n = d.rect("graphics.prop.tracking");
    let (cx, cy) = (n[0] + n[2] / 2.0, n[1] + n[3] / 2.0);
    d.ok("ui.drag", json!({"from": {"x": cx, "y": cy}, "to": {"x": cx + 60.0, "y": cy}, "steps": 6}));
    d.frames(4);
    let k = keys(&mut d);
    assert_eq!(k.len(), 2, "{k:?}");
    // the clip starts at 0, where the first keyframe was set, so the second one sits at the playhead
    let playhead = d.harness.state().session.playhead().0;
    assert_eq!((k[0].0, k[1].0), (0, playhead), "the keyframes are where the playhead was: {k:?}");
    assert_eq!(k[0].1, 0.0, "the first keyframe keeps its value: {k:?}");
    assert!(k[1].1 > 10.0, "the new keyframe has the dragged value: {k:?}");
    // letter spacing now animates: halfway between the keyframes the value is in between
    let mid = {
        let s = &d.harness.state().session;
        let (_, it) = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap();
        let e = it.effects.iter().find(|e| e.effect == "graphic_text").unwrap();
        e.param("tracking").unwrap().value_at(filmcraft_time::Tick((k[0].0 + k[1].0) / 2)).as_f64().unwrap()
    };
    assert!(mid > 0.0 && mid < k[1].1, "{mid} between 0 and {}", k[1].1);
    d.ok("ui.click", json!({"id": "graphics.prop.tracking.stopwatch"}));
    d.frames(2);
    assert!(keys(&mut d).is_empty(), "the stopwatch turns keyframing off");
    d.shot("tracking-stopwatch");
}

/// Text panel ▸ Graphics (#1487): the text of every text layer in the sequence, in timeline
/// order, searchable; the timecode goes to the clip and selects the layer, and the text edits in
/// place as one undo step.
#[test]
fn the_text_panels_graphics_tab_lists_and_edits_graphic_text() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let mut clips = Vec::new();
    for (sec, text) in [(6.0, "Closing credits"), (1.0, "Opening title")] {
        d.exec("playhead.set", json!({"seconds": sec}));
        let r = d.exec("graphics.newText", json!({"text": text, "seconds": 2}));
        clips.push(r["clip"].as_u64().unwrap());
    }
    let (credits, title) = (clips[0], clips[1]);
    d.exec("playhead.set", json!({"seconds": 10.0}));
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    d.frames(3);
    let rows = |d: &mut Driver| -> Vec<String> {
        let v = d.ok("ui.elements", json!({"prefix": "text.graphics."}));
        v.as_array().unwrap().iter().filter(|e| e["id"].as_str().unwrap().ends_with(".row")).map(|e| e["label"].as_str().unwrap_or("").to_string()).collect()
    };
    assert_eq!(rows(&mut d), ["Opening title", "Closing credits"], "in timeline order");
    // search
    d.ok("ui.click", json!({"id": "text.graphics.search"}));
    d.ok("ui.type", json!({"text": "CRED"}));
    d.frames(3);
    assert_eq!(rows(&mut d), ["Closing credits"]);
    d.ok("ui.key", json!({"key": "A", "command": true}));
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(3);
    assert_eq!(rows(&mut d).len(), 2);
    // the timecode goes to the clip and selects its layer
    d.ok("ui.click", json!({"id": format!("text.graphics.{credits}.0.goto")}));
    d.frames(3);
    let start = d.harness.state().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(credits)).unwrap().1.start;
    assert_eq!(d.harness.state().session.playhead(), start);
    assert_eq!(d.harness.state().session.state.selection, vec![filmcraft_project::ClipId(credits)]);
    assert_eq!(d.harness.state().session.state.graphic_layers, vec![0]);
    // edit the title's text in place
    let undo0 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    d.ok("ui.click", json!({"id": format!("text.graphics.{title}.0.text")}));
    d.ok("ui.key", json!({"key": "A", "command": true}));
    d.ok("ui.type", json!({"text": "Night Drive"}));
    d.ok("ui.click", json!({"id": "text.graphics.search"}));
    d.frames(3);
    let text = text_param(&mut d, title, "text");
    assert_eq!(text, Some(filmcraft_project::ParamValue::Text("Night Drive".into())));
    assert_eq!(d.exec("history.list", json!({}))["undo"].as_array().unwrap().len(), undo0 + 1, "one undo step");
    assert_eq!(rows(&mut d), ["Night Drive", "Closing credits"]);
    d.shot("text-panel-graphics");
}

#[test]
fn graphics_list_reveals_timeline_selection_once_without_moving_focus() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let mut clips = Vec::new();
    for i in 0..24 {
        d.exec("playhead.set", json!({"seconds": i}));
        let title = d.exec("graphics.newText", json!({"text": format!("Title {i}"), "seconds": 0.5}));
        clips.push(title["clip"].as_u64().unwrap());
    }
    let (first, last) = (clips[0], clips[23]);
    d.exec("playhead.set", json!({"seconds": 0.0}));
    d.exec("graphics.selectLayer", json!({"clip": first, "layers": []}));
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    d.frames(30);

    let panel = d.rect("panel.Text");
    let search = d.rect("text.graphics.search");
    let (top, bottom) = (search[1] + search[3], panel[1] + panel[3]);
    let last_row = format!("text.graphics.{last}.0.row");
    let center = |d: &mut Driver| {
        let row = d.rect(&last_row);
        row[1] + row[3] / 2.0
    };
    assert!(center(&mut d) > bottom, "the last title starts below the list");

    let (label, track) = {
        let q = d.app().session.active_sequence().unwrap();
        let (track, clip) = q.find_item(filmcraft_project::ClipId(last)).unwrap();
        let index = q.video_tracks.iter().position(|t| t.id == track).unwrap() + 1;
        let timecode = filmcraft_time::format_time(clip.start, q.settings.frame_rate, q.settings.drop_frame, filmcraft_time::TimeDisplay::Timecode, 48_000);
        (timecode, index)
    };
    let announcement = format!("Selected graphic on V{track} at {label}");
    let playhead = d.app().session.playhead();
    let focus = d.harness.ctx.memory(|m| m.focused());
    d.exec("timeline.select", json!({"clips": [last], "add": true}));
    let status = d.harness.get_by_role_and_label(Role::Status, announcement.as_str());
    assert_eq!(status.accesskit_node().live(), Live::Polite);
    let announced = |d: &Driver| d.harness.query_all_by_label_contains(announcement.as_str()).any(|n| n.accesskit_node().role() == Role::Status);
    d.frames(1);
    assert!(!announced(&d), "announce the selection only once");
    d.frames(30);
    assert!((top..bottom).contains(&center(&mut d)), "selection brings the last title into view");
    assert_eq!(d.app().session.playhead(), playhead);
    assert_eq!(d.harness.ctx.memory(|m| m.focused()), focus, "following leaves keyboard focus alone");
    assert!(d.app().session.state.graphic_layers.is_empty(), "following a clip does not select a layer");
    let goto = d.harness.get_by_role_and_label(Role::Button, label.as_str());
    assert_eq!(goto.accesskit_node().toggled(), Some(egui::accesskit::Toggled::True));
    assert!(!goto.is_focused(), "following timeline selection leaves keyboard focus alone");

    d.ok("ui.scroll", json!({"x": search[0] + 30.0, "y": (top + bottom) / 2.0, "dy": 2000.0}));
    d.frames(30);
    assert!(center(&mut d) > bottom, "manual scrolling stays put while selection is unchanged");
    assert!(!announced(&d), "manual scrolling does not announce again");

    d.exec("timeline.select", json!({"clips": []}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": [last]}));
    assert!(announced(&d), "selecting the clip again after a deselection announces it again");
    d.frames(30);
    assert!((top..bottom).contains(&center(&mut d)), "and brings it into view again");
}

/// The announcement the Graphics list makes when it follows `clip`.
fn follow_announcement(d: &mut Driver, clip: u64) -> String {
    let q = d.app().session.active_sequence().unwrap();
    let (track, item) = q.find_item(filmcraft_project::ClipId(clip)).unwrap();
    let index = q.video_tracks.iter().position(|t| t.id == track).unwrap() + 1;
    let timecode = filmcraft_time::format_time(item.start, q.settings.frame_rate, q.settings.drop_frame, filmcraft_time::TimeDisplay::Timecode, 48_000);
    format!("Selected graphic on V{index} at {timecode}")
}

/// Lets go of the focused field, as leaving it with the mouse or Tab does.
fn release_focus(d: &mut Driver) {
    let focused = d.harness.ctx.memory(|m| m.focused()).expect("a field has the keyboard");
    d.harness.ctx.memory_mut(|m| m.surrender_focus(focused));
    assert_eq!(d.harness.ctx.memory(|m| m.focused()), None, "the field let go");
}

/// Looks at the live region now and after each of `frames` frames, and says for each of `texts`
/// whether it was announced in any of those looks (an announcement lasts one frame).
fn announced_within(d: &mut Driver, texts: &[&str], frames: usize) -> Vec<bool> {
    let mut seen = vec![false; texts.len()];
    for i in 0..=frames {
        if i > 0 {
            d.frames(1);
        }
        for (hit, text) in seen.iter_mut().zip(texts) {
            *hit |= d.harness.query_all_by_label_contains(text).any(|n| n.accesskit_node().role() == Role::Status);
        }
    }
    seen
}

/// Twenty-four one-line titles on the demo sequence with the Graphics tab open and the first selected.
fn many_titles(d: &mut Driver) -> Vec<u64> {
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let mut clips = Vec::new();
    for i in 0..24 {
        d.exec("playhead.set", json!({"seconds": i}));
        clips.push(d.exec("graphics.newText", json!({"text": format!("Title {i}"), "seconds": 0.5}))["clip"].as_u64().unwrap());
    }
    d.exec("playhead.set", json!({"seconds": 0.0}));
    d.exec("graphics.selectLayer", json!({"clip": clips[0], "layers": []}));
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    d.frames(30);
    clips
}

#[test]
fn graphics_list_follows_the_newest_selection_while_an_earlier_reveal_waits() {
    let mut d = Driver::demo();
    let clips = many_titles(&mut d);
    let (earlier, newest) = (clips[5], clips[23]);
    // a text field holds the keyboard, so the reveal has to wait
    d.ok("ui.click", json!({"id": "text.graphics.search"}));
    d.ok("ui.type", json!({"text": "Title"}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": [earlier], "add": true}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": [newest], "add": true}));
    let (earlier_text, newest_text) = (follow_announcement(&mut d, earlier), follow_announcement(&mut d, newest));
    assert_eq!(announced_within(&mut d, &[&earlier_text, &newest_text], 3), [false, false], "nothing is announced while the search field has the keyboard");
    release_focus(&mut d);
    let seen = announced_within(&mut d, &[&earlier_text, &newest_text], 5);
    d.frames(30);
    assert_eq!(seen, [false, true], "only the newest selection is announced once the field lets go");
    let (search, panel) = (d.rect("text.graphics.search"), d.rect("panel.Text"));
    let row = d.rect(&format!("text.graphics.{newest}.0.row"));
    assert!(((search[1] + search[3])..(panel[1] + panel[3])).contains(&(row[1] + row[3] / 2.0)), "the newest title is in view");
}

#[test]
fn graphics_list_does_not_follow_a_row_chosen_by_editing_it() {
    let mut d = Driver::demo();
    let clips = many_titles(&mut d);
    let (panel, search) = (d.rect("panel.Text"), d.rect("text.graphics.search"));
    let (top, bottom) = (search[1] + search[3], panel[1] + panel[3]);
    let edited = clips[3];
    let edited_row = format!("text.graphics.{edited}.0.row");
    let center = |d: &mut Driver| {
        let row = d.rect(&edited_row);
        row[1] + row[3] / 2.0
    };
    d.ok("ui.click", json!({"id": format!("text.graphics.{edited}.0.text")}));
    d.frames(5);
    assert_eq!(d.app().session.state.selection, vec![filmcraft_project::ClipId(edited)], "focusing the text selects its clip");
    d.ok("ui.scroll", json!({"x": search[0] + 30.0, "y": (top + bottom) / 2.0, "dy": -2000.0}));
    d.frames(10);
    assert!(center(&mut d) < top, "the edited row scrolled out above the list");
    let text = follow_announcement(&mut d, edited);
    release_focus(&mut d);
    assert_eq!(announced_within(&mut d, &[&text], 5), [false], "leaving the edited row does not announce it");
    d.frames(30);
    assert!(center(&mut d) < top, "leaving the edited row does not scroll back to it");
}

#[test]
fn graphics_list_does_not_announce_a_row_chosen_with_its_timecode() {
    let mut d = Driver::demo();
    let clips = many_titles(&mut d);
    let chosen = clips[3];
    let text = follow_announcement(&mut d, chosen);
    d.ok("ui.click", json!({"id": format!("text.graphics.{chosen}.0.goto")}));
    assert_eq!(d.app().session.state.selection, vec![filmcraft_project::ClipId(chosen)], "the timecode selects its clip");
    assert_eq!(announced_within(&mut d, &[&text], 5), [false], "the list does not announce the user's own click");
}

#[test]
fn graphics_list_drops_a_waiting_reveal_when_its_timecode_is_clicked() {
    let mut d = Driver::demo();
    let clips = many_titles(&mut d);
    let chosen = clips[3];
    // the search field holds the keyboard, so the reveal of the added clip waits
    d.ok("ui.click", json!({"id": "text.graphics.search"}));
    d.ok("ui.type", json!({"text": "Title"}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": [chosen], "add": true}));
    d.frames(3);
    let text = follow_announcement(&mut d, chosen);
    d.ok("ui.click", json!({"id": format!("text.graphics.{chosen}.0.goto")}));
    let mut seen = announced_within(&mut d, &[&text], 3)[0];
    if d.harness.ctx.memory(|m| m.focused()).is_some() {
        release_focus(&mut d);
    }
    seen |= announced_within(&mut d, &[&text], 5)[0];
    assert!(!seen, "the waiting reveal of the clip the user just chose is not announced once the field lets go");
}

#[test]
fn graphics_list_reveals_a_clip_whose_selected_layer_is_a_shape() {
    let mut d = Driver::demo();
    let clips = many_titles(&mut d);
    let mixed = clips[23];
    let shape = d.exec("graphics.newShape", json!({"clip": mixed, "shape": "ellipse"}))["layer"].as_u64().unwrap() as usize;
    d.exec("graphics.selectLayer", json!({"clip": mixed, "layers": [shape]}));
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(3);
    let text = follow_announcement(&mut d, mixed);
    d.exec("timeline.select", json!({"clips": [mixed]}));
    assert_eq!(d.app().session.state.graphic_layers, vec![shape], "the selected shape layer stays selected");
    assert_eq!(announced_within(&mut d, &[&text], 5), [true], "the clip is revealed although none of its text rows is selected");
}

#[test]
fn graphics_list_follows_a_clip_reselected_while_the_tab_was_hidden() {
    let mut d = Driver::demo();
    let clips = many_titles(&mut d);
    let last = clips[23];
    let (panel, search) = (d.rect("panel.Text"), d.rect("text.graphics.search"));
    let (top, bottom) = (search[1] + search[3], panel[1] + panel[3]);
    let last_row = format!("text.graphics.{last}.0.row");
    d.exec("timeline.select", json!({"clips": [last]}));
    d.frames(30);
    d.ok("ui.scroll", json!({"x": search[0] + 30.0, "y": (top + bottom) / 2.0, "dy": 2000.0}));
    d.frames(10);
    let center = |d: &mut Driver| {
        let row = d.rect(&last_row);
        row[1] + row[3] / 2.0
    };
    assert!(center(&mut d) > bottom, "the last title scrolled out below the list");
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": [last]}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    d.frames(30);
    assert!((top..bottom).contains(&center(&mut d)), "the clip selected again while the tab was hidden is brought into view");
}

#[test]
fn graphics_list_stays_put_when_the_tab_returns_with_the_selection_unchanged() {
    let mut d = Driver::demo();
    let clips = many_titles(&mut d);
    let last = clips[23];
    let (panel, search) = (d.rect("panel.Text"), d.rect("text.graphics.search"));
    let (top, bottom) = (search[1] + search[3], panel[1] + panel[3]);
    let last_row = format!("text.graphics.{last}.0.row");
    d.exec("timeline.select", json!({"clips": [last]}));
    d.frames(30);
    d.ok("ui.scroll", json!({"x": search[0] + 30.0, "y": (top + bottom) / 2.0, "dy": 2000.0}));
    d.frames(10);
    let text = follow_announcement(&mut d, last);
    let center = |d: &mut Driver| {
        let row = d.rect(&last_row);
        row[1] + row[3] / 2.0
    };
    assert!(center(&mut d) > bottom, "the selected title scrolled out below the list");
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    assert_eq!(announced_within(&mut d, &[&text], 5), [false], "returning to the tab does not announce an unchanged selection");
    d.frames(30);
    assert!(center(&mut d) > bottom, "returning to the tab keeps the user's scroll position");
}

#[test]
fn graphics_list_follows_a_selection_made_before_the_text_panel_first_opened_on_captions() {
    let mut d = Driver::demo();
    let mut clips = Vec::new();
    for i in 0..24 {
        d.exec("playhead.set", json!({"seconds": i}));
        clips.push(d.exec("graphics.newText", json!({"text": format!("Title {i}"), "seconds": 0.5}))["clip"].as_u64().unwrap());
    }
    let last = clips[23];
    d.exec("playhead.set", json!({"seconds": 0.0}));
    d.exec("timeline.select", json!({"clips": [last]}));
    d.frames(3);
    // the Text panel opens for the first time, on its Captions tab
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    d.frames(30);
    let (panel, search) = (d.rect("panel.Text"), d.rect("text.graphics.search"));
    let row = d.rect(&format!("text.graphics.{last}.0.row"));
    assert!(
        ((search[1] + search[3])..(panel[1] + panel[3])).contains(&(row[1] + row[3] / 2.0)),
        "the selection made before the panel first opened is brought into view on the first visit to Graphics"
    );
}

#[test]
fn graphics_list_narrows_only_the_first_graphic_clips_layers() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let shape = d.exec("graphics.newShape", json!({"shape": "rectangle"}))["clip"].as_u64().unwrap();
    let title = d.exec("graphics.newText", json!({"text": "First layer"}))["clip"].as_u64().unwrap();
    d.exec("graphics.newText", json!({"clip": title, "text": "Second layer"}));
    assert_eq!(d.exec("graphics.newShape", json!({"clip": title, "shape": "ellipse"}))["layer"].as_u64(), Some(2));
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    let toggled = |d: &mut Driver, layer| {
        let r = d.rect(&format!("text.graphics.{title}.{layer}.goto"));
        d.harness
            .query_all_by_role(Role::Button)
            .find(|node| node.accesskit_node().toggled().is_some() && (r[1]..r[1] + r[3]).contains(&f64::from(node.rect().center().y)))
            .expect("the layer's timecode button")
            .accesskit_node()
            .toggled()
    };
    // a selected shape layer of the clip's own selects none of its text rows
    d.exec("graphics.selectLayer", json!({"clip": title, "layers": [2]}));
    d.frames(3);
    assert_eq!(toggled(&mut d, 0), Some(egui::accesskit::Toggled::False));
    assert_eq!(toggled(&mut d, 1), Some(egui::accesskit::Toggled::False));
    // a shape-only clip selected first owns the layer selection; the text clip stays whole
    d.exec("graphics.selectLayer", json!({"clip": shape, "layers": [0]}));
    d.exec("timeline.select", json!({"clips": [title], "add": true}));
    d.frames(3);
    assert_eq!(toggled(&mut d, 0), Some(egui::accesskit::Toggled::True));
    assert_eq!(toggled(&mut d, 1), Some(egui::accesskit::Toggled::True));
}

#[test]
fn graphics_list_distinguishes_the_explicitly_selected_text_layer() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let clip = d.exec("graphics.newText", json!({"text": "First layer"}))["clip"].as_u64().unwrap();
    let second = d.exec("graphics.newText", json!({"clip": clip, "text": "Second layer"}))["layer"].as_u64().unwrap();
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));

    let label = {
        let q = d.app().session.active_sequence().unwrap();
        let start = q.find_item(filmcraft_project::ClipId(clip)).unwrap().1.start;
        filmcraft_time::format_time(start, q.settings.frame_rate, q.settings.drop_frame, filmcraft_time::TimeDisplay::Timecode, 48_000)
    };
    let selected = |d: &mut Driver, layer| {
        let r = d.rect(&format!("text.graphics.{clip}.{layer}.goto"));
        d.harness
            .query_all_by_label(label.as_str())
            .find(|node| node.accesskit_node().role() == Role::Button && (r[1]..r[1] + r[3]).contains(&f64::from(node.rect().center().y)))
            .expect("the layer's timecode button")
            .accesskit_node()
            .toggled()
    };
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [second]}));
    d.frames(3);
    assert_eq!(selected(&mut d, 0), Some(egui::accesskit::Toggled::False));
    assert_eq!(selected(&mut d, second), Some(egui::accesskit::Toggled::True));
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": []}));
    d.frames(3);
    assert_eq!(selected(&mut d, 0), Some(egui::accesskit::Toggled::True));
    assert_eq!(selected(&mut d, second), Some(egui::accesskit::Toggled::True));
}

/// Keyframed text: the Graphics tab shows a clip's text at the clip's start when the playhead is
/// past the clip, and an edit is written there (not at the clip's last frame), so the value shown
/// is the one that changes.
#[test]
fn a_graphics_tab_edit_writes_keyframed_text_where_it_is_shown() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.exec("playhead.set", json!({"seconds": 1.0}));
    let clip = d.exec("graphics.newText", json!({"text": "Start", "seconds": 2}))["clip"].as_u64().unwrap();
    let it = d.harness.state().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
    // animate the text: "Start" at the clip's start, "End" near its end
    d.exec("effects.toggleAnimation", json!({"clip": clip, "effect": "graphic_text", "param": "text"}));
    let late = it.start.0 + (it.duration.0 * 9) / 10;
    d.exec("graphics.set", json!({"clip": clip, "layer": 0, "props": {"text": "End"}, "time": late}));
    // the playhead past the clip: the row shows the start's text
    d.exec("playhead.set", json!({"seconds": 10.0}));
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": format!("text.graphics.{clip}.0.text")}));
    d.ok("ui.key", json!({"key": "A", "command": true}));
    d.ok("ui.type", json!({"text": "Edited"}));
    d.ok("ui.click", json!({"id": "text.graphics.search"}));
    d.frames(3);
    let at = |d: &mut Driver, t: i64| {
        let it = d.harness.state().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
        let mt = it.effect_time_at(filmcraft_time::Tick(t));
        it.effects.iter().find(|e| e.effect == "graphic_text").unwrap().param("text").unwrap().value_at(mt)
    };
    assert_eq!(at(&mut d, it.start.0), filmcraft_project::ParamValue::Text("Edited".into()), "the shown (start) value changed");
    assert_eq!(at(&mut d, late), filmcraft_project::ParamValue::Text("End".into()), "the end keeps its own");
}

/// Click the entry labelled `label` of the open drop-down list with the pointer.
fn pick(d: &mut Driver, label: &str) {
    let r = d.harness.get_by_label(label).rect();
    d.ok("ui.click", json!({"x": (r.min.x + r.max.x) / 2.0, "y": (r.min.y + r.max.y) / 2.0}));
    d.frames(3);
}

/// #3539: Effect Controls' Text rows for Font and Font Style are drop-downs of the installed
/// families and styles (like the Text panel's), and picking one applies it to the text layer.
#[test]
fn effect_controls_font_and_style_are_drop_downs_that_apply() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let clip = d.exec("graphics.newText", json!({"text": "Night Drive"}))["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.ok("ui.panel.show", json!({"panel": "Effect Controls"}));
    d.frames(4);
    let fams = filmcraft_text::families();
    let fam = fams.iter().map(|(f, _)| f.clone()).find(|f| f != "Inter").expect("another family");
    let font = d
        .ok("ui.elements", json!({"prefix": "effectControls.text."}))
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["id"].as_str())
        .find(|id| id.ends_with(".font"))
        .expect("font row")
        .to_string();
    // the Text rows sit below the fold of the short panel: scroll them into view
    for _ in 0..10 {
        if d.rect(&font)[1] < 440.0 {
            break;
        }
        d.ok("ui.scroll", json!({"x": 150.0, "y": 300.0, "dy": -120.0}));
        d.frames(2);
    }
    let r = d.rect(&font);
    assert!(r[2] <= 150.0 + 0.5, "the drop-down never asks for more than the value column holds: {r:?}");
    d.ok("ui.click", json!({"id": font}));
    d.frames(3);
    // every visible option is addressable by id (review of #3588)
    let opts = d.ok("ui.elements", json!({"prefix": format!("{font}.option.")}));
    let want = format!("{font}.option.{fam}");
    assert!(opts.as_array().unwrap().iter().any(|e| e["id"].as_str() == Some(want.as_str())), "no {want}");
    pick(&mut d, &fam);
    assert_eq!(text_param(&mut d, clip, "font"), Some(filmcraft_project::ParamValue::Text(fam.clone())), "picking a family applies it");
    // the style list follows the family
    let style_id = font.replace(".font", ".font_style");
    d.ok("ui.click", json!({"id": style_id}));
    d.frames(3);
    pick(&mut d, "Bold Italic");
    assert_eq!(text_param(&mut d, clip, "font_style"), Some(filmcraft_project::ParamValue::Text("Bold Italic".into())), "picking a style applies it");
}

/// #4625: with several text clips selected, a text property changed in the Properties panel
/// (Font Size, Font) is set on every selected text clip, not only the first one shown there. A
/// clip on a locked track keeps its value, and one undo restores each clip's own size.
#[test]
fn a_text_property_change_applies_to_every_selected_text_clip() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let clips: Vec<u64> = (0..3).map(|i| d.exec("graphics.newText", json!({"text": format!("Title {i}")}))["clip"].as_u64().unwrap()).collect();
    for (clip, size) in clips.iter().zip([60, 80, 90]) {
        d.exec("graphics.set", json!({"clip": clip, "layer": 0, "props": {"size": size}}));
    }
    let locked_track = {
        let q = d.harness.state().session.active_sequence().unwrap();
        q.video_tracks.iter().position(|t| t.items.iter().any(|it| it.id.0 == clips[2])).unwrap()
    };
    d.exec("timeline.setTrack", json!({"track": format!("V{}", locked_track + 1), "locked": true}));
    d.exec("timeline.select", json!({"clips": clips, "linked": false}));
    d.frames(4);
    let size = |d: &mut Driver, clip: u64| text_param(d, clip, "size").and_then(|v| v.as_f64()).unwrap();
    let before = d.harness.state().session.project.clone();
    let n = d.harness.state().session.history.undo.len();
    let r = d.rect("graphics.prop.size");
    d.ok(
        "ui.drag",
        json!({"from": {"x": r[0] + r[2] / 2.0, "y": r[1] + r[3] / 2.0}, "to": {"x": r[0] + r[2] / 2.0 + 80.0, "y": r[1] + r[3] / 2.0}, "steps": 8}),
    );
    d.frames(3);
    let first = size(&mut d, clips[0]);
    assert_ne!(first, 60.0, "the drag changed the size shown in the panel");
    assert_eq!(size(&mut d, clips[1]), first, "the other selected text clip gets the same size");
    assert_eq!(size(&mut d, clips[2]), 90.0, "a clip on a locked track keeps its size");
    assert_eq!(d.harness.state().session.history.undo.len(), n + 1, "the drag is one undo step for every clip");
    d.exec("edit.undo", json!({}));
    assert_eq!(*d.harness.state().session.project, *before, "one undo restores every clip's own size");
    // Font: picking a family in the drop-down sets it on every selected text clip
    let fam = filmcraft_text::picker_families()
        .into_iter()
        .map(|(f, _)| f)
        .find(|f| Some(filmcraft_project::ParamValue::Text(f.clone())) != text_param(&mut d, clips[0], "font"))
        .expect("another family");
    d.ok("ui.click", json!({"id": "graphics.prop.font"}));
    d.frames(3);
    pick(&mut d, &fam);
    for clip in &clips[..2] {
        assert_eq!(text_param(&mut d, *clip, "font"), Some(filmcraft_project::ParamValue::Text(fam.clone())), "clip {clip} has the picked family");
    }
    assert_ne!(text_param(&mut d, clips[2], "font"), Some(filmcraft_project::ParamValue::Text(fam.clone())), "the locked clip keeps its family");
}
