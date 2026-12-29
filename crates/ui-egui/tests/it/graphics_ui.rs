//! Graphics UI, driven headless through the control channel (like `scripted.rs`): the Type tool
//! creates a text layer on the Program monitor, typing and keys edit it, the Properties panel's
//! controls style it, the Selection tool moves it.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the test also renders the UI with wgpu (works without a
//! window or an unlocked screen) and writes PNGs there for review.

use crate::support::{Drive, Launch, builder, demo_session, driver, rect_of, reveal_in_panel, save_shot, shots_dir, with_shots};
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

/// The Layers section heads the Properties panel as every other property section does: its title is set at the
/// same heading size as the Text section's (row 1816: it was set smaller, as a plain section title).
#[test]
fn the_layers_heading_is_the_size_of_the_other_property_headings() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.exec("playhead.set", json!({"seconds": 2}));
    d.ok("ui.set", json!({"tool": "Type"}));
    d.frames(3);
    let pic = d.rect("program.picture");
    d.ok("ui.click", json!({"x": pic[0] + pic[2] * 0.2, "y": pic[1] + pic[3] * 0.35}));
    d.ok("ui.type", json!({"text": "Night Drive"}));
    d.frames(3);
    let height = |d: &Driver, title: &str| {
        crate::support::painted_texts(&d.harness)
            .iter()
            .find(|shape| shape.galley.text() == title)
            .map(|shape| shape.galley.size().y)
            .unwrap_or_else(|| panic!("the {title} heading is painted"))
    };
    let (layers, text) = (height(&d, "Layers"), height(&d, "Text"));
    assert!((layers - text).abs() < 0.5, "the Layers heading is {layers} tall, the Text heading {text}");
}

fn assert_graphic_navigation_resets_range_anchor(d: &mut Driver, clip: u64, other_clip: u64) {
    for draw_other_graphic in [true, false] {
        d.ok("ui.click", json!({"id": "graphics.layers.0"}));
        d.frames(3);
        assert_eq!(d.harness.state().session.state.graphic_layers, [0]);
        let row2 = d.rect("graphics.layers.2");
        d.ok("ui.click", json!({"x": row2[0] + row2[2] / 2.0, "y": row2[1] + row2[3] / 2.0, "modifiers": {"command": true}}));
        d.frames(3);
        assert_eq!(d.harness.state().session.state.graphic_layers, [0, 2], "row 2 is the anchor of the exact saved layer set");

        if draw_other_graphic {
            d.exec("timeline.select", json!({"clips": [other_clip], "linked": false}));
            d.frames(3);
            d.exec("timeline.select", json!({"clips": [clip], "linked": false}));
            d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0, 2]}));
        } else {
            // Both successful commands run against the real session before Properties draws again.
            let session = &mut d.harness.state_mut().session;
            session.execute("graphics.selectLayer", json!({"clip": other_clip, "layers": [0]})).unwrap();
            assert_eq!(session.state.selection, [filmcraft_project::ClipId(other_clip)]);
            session.execute("graphics.selectLayer", json!({"clip": clip, "layers": [0, 2]})).unwrap();
        }
        assert_eq!(d.harness.state().session.state.graphic_layers, [0, 2], "the original graphic returns with the identical ordered selection");
        d.frames(3);
        let row4 = d.rect("graphics.layers.4");
        d.ok("ui.click", json!({"x": row4[0] + row4[2] / 2.0, "y": row4[1] + row4[3] / 2.0, "modifiers": {"shift": true}}));
        d.frames(3);
        let mut returned_range = d.harness.state().session.state.graphic_layers.clone();
        returned_range.sort_unstable();
        assert_eq!(returned_range, [0, 1, 2, 3, 4], "after A-to-B-to-A, restoring [0, 2] seeds a fresh range anchor at its first selected row");
    }

    let timeline_selection = d.harness.state().session.state.selection.clone();
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.frames(3);
    assert_eq!(d.harness.state().session.state.graphic_layers.len(), 5, "focused layer list selects every layer");
    assert_eq!(d.harness.state().session.state.selection, timeline_selection, "Select All leaves the timeline selection alone");

    d.ok("ui.click", json!({"id": "graphics.layers.0"}));
    d.frames(3);
    let row2 = d.rect("graphics.layers.2");
    d.ok("ui.click", json!({"x": row2[0] + row2[2] / 2.0, "y": row2[1] + row2[3] / 2.0, "modifiers": {"command": true}}));
    d.frames(3);
    let mut saved_selection = d.harness.state().session.state.graphic_layers.clone();
    saved_selection.sort_unstable();
    assert_eq!(saved_selection, [0, 2], "the same-set return control begins with row 2 as its stale anchor");
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(3);
    assert!(d.find_element("graphics.layers.list").is_none(), "the standard Properties fallback replaces the Layers list when no graphic is selected");
    d.exec("timeline.select", json!({"clips": [clip], "linked": false}));
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0, 2]}));
    d.frames(3);
    let row4 = d.rect("graphics.layers.4");
    d.ok("ui.click", json!({"x": row4[0] + row4[2] / 2.0, "y": row4[1] + row4[3] / 2.0, "modifiers": {"shift": true}}));
    d.frames(3);
    let mut returned_after_empty = d.harness.state().session.state.graphic_layers.clone();
    returned_after_empty.sort_unstable();
    assert_eq!(returned_after_empty, [0, 1, 2, 3, 4], "A-to-no-graphic-to-A clears the standard Properties panel's old range anchor");
}

fn assert_grouped_layer_drag_is_one_undo_step(d: &mut Driver, clip: u64) {
    let layer_positions = |d: &mut Driver| {
        d.exec("graphics.list", json!({"clip": clip}))["layers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|layer| {
                let p = &layer["position"];
                (p[0].as_f64().unwrap(), p[1].as_f64().unwrap())
            })
            .collect::<Vec<_>>()
    };
    let before = layer_positions(d);
    let undo = d.harness.state().session.history.undo.len();
    let layer = d.rect(&format!("program.layer.{clip}.0"));
    let (x, y) = (layer[0] + layer[2] / 4.0, layer[1] + layer[3] / 2.0);
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + 45.0, "y": y + 25.0}, "steps": 5}));
    d.frames(4);
    let after = layer_positions(d);
    let delta = |at: usize| (after[at].0 - before[at].0, after[at].1 - before[at].1);
    for at in 0..5 {
        assert!(delta(at).0 > 10.0 && delta(at).1 > 5.0, "mixed layer {at} moved: {:?} -> {:?}", before[at], after[at]);
        assert!((delta(at).0 - delta(0).0).abs() < 0.01 && (delta(at).1 - delta(0).1).abs() < 0.01, "layer {at} kept its relative position");
    }
    assert_eq!(d.harness.state().session.history.undo.len(), undo + 1, "the grouped drag is one undo step");
    d.exec("edit.undo", json!({}));
    assert_eq!(layer_positions(d), before, "one Undo restores every mixed layer");
}

#[test]
fn layers_list_selects_ranges_and_select_all_only_when_focused() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let clip = d.exec("graphics.newShape", json!({"shape": "rectangle", "position": [500, 400], "size": [240, 160]}))["clip"].as_u64().unwrap();
    d.exec("graphics.newShape", json!({"clip": clip, "shape": "ellipse", "position": [1000, 400], "size": [200, 200]}));
    d.exec("graphics.newShape", json!({"clip": clip, "shape": "rectangle", "position": [1400, 800], "size": [200, 120]}));
    d.exec("graphics.newShape", json!({"clip": clip, "shape": "ellipse", "position": [1800, 700], "size": [180, 180]}));
    d.exec("graphics.newText", json!({"clip": clip, "text": "Mixed layer", "position": [500, 400], "size": 100}));
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.ok("ui.click", json!({"id": "essentialGraphics.tab.edit"}));
    d.frames(5);

    let row1: Vec<_> = d.elements("graphics.layers.1").into_iter().filter(|element| element["id"] == "graphics.layers.1").collect();
    let first = rect_of(&row1[0]);
    d.ok("ui.click", json!({"x": first[0] + first[2] / 2.0, "y": first[1] + first[3] / 2.0}));
    d.frames(3);
    assert_eq!(d.harness.state().session.state.graphic_layers, [1]);
    let row3: Vec<_> = d.elements("graphics.layers.3").into_iter().filter(|element| element["id"] == "graphics.layers.3").collect();
    let third = row3
        .iter()
        .map(rect_of)
        .min_by(|a, b| {
            let distance = |rect: &[f64; 4]| (rect[0] - first[0]).abs() + (rect[1] - first[1] - 2.0 * first[3]).abs();
            distance(a).total_cmp(&distance(b))
        })
        .expect("the same panel's third layer row");
    d.ok("ui.click", json!({"x": third[0] + third[2] / 2.0, "y": third[1] + third[3] / 2.0, "modifiers": {"shift": true}}));
    d.frames(3);
    let mut selected = d.harness.state().session.state.graphic_layers.clone();
    selected.sort_unstable();
    assert_eq!(selected, [1, 2, 3], "Shift selects the visual-order range from the anchor");

    let toggle = third;
    d.ok("ui.click", json!({"x": toggle[0] + toggle[2] / 2.0, "y": toggle[1] + toggle[3] / 2.0, "modifiers": {"command": true}}));
    d.frames(3);
    let mut toggled = d.harness.state().session.state.graphic_layers.clone();
    toggled.sort_unstable();
    assert_eq!(toggled, [1, 2], "Command toggles a selected layer out");

    let program_layer = d.rect(&format!("program.layer.{clip}.0"));
    d.ok("ui.click", json!({"x": program_layer[0] + program_layer[2] / 4.0, "y": program_layer[1] + program_layer[3] / 2.0}));
    d.frames(3);
    assert_eq!(d.harness.state().session.state.graphic_layers, [0], "Program Monitor selection updates the shared layer set");
    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    d.frames(5);
    assert_eq!(d.harness.state().session.state.graphic_layers, [0], "Properties mirrors Program Monitor selection");
    assert_eq!(
        d.find_element("graphics.layers.0").and_then(|row| row["selected"].as_bool()),
        Some(true),
        "Properties exposes the Program Monitor selection as selected"
    );
    d.ok("ui.click", json!({"id": "graphics.layers.2"}));
    d.frames(3);
    assert_eq!(d.harness.state().session.state.graphic_layers, [2], "Properties selection updates the Program Monitor group");

    let other_clip = d.exec("graphics.newShape", json!({"shape": "rectangle", "position": [900, 1200], "frame": 300}))["clip"].as_u64().unwrap();
    d.exec("graphics.newShape", json!({"clip": other_clip, "shape": "ellipse"}));
    d.exec("graphics.newShape", json!({"clip": other_clip, "shape": "rectangle"}));
    d.exec("timeline.select", json!({"clips": [clip, other_clip], "linked": false}));
    d.frames(3);
    let selected_timeline_clips: Vec<_> = d.harness.state().session.state.selection.iter().map(|clip| clip.0).collect();
    assert_eq!(selected_timeline_clips, [clip, other_clip], "the Timeline really holds both graphics");
    d.ok("ui.click", json!({"id": "graphics.layers.1"}));
    d.frames(3);
    let selected_timeline_clips: Vec<_> = d.harness.state().session.state.selection.iter().map(|clip| clip.0).collect();
    assert_eq!(selected_timeline_clips, [clip, other_clip], "editing the selected graphic layers preserves a multi-clip Timeline selection");

    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.frames(3);
    assert_eq!(d.harness.state().session.state.graphic_layers.len(), 5, "Select All follows the focused Layers list");
    let selected_timeline_clips: Vec<_> = d.harness.state().session.state.selection.iter().map(|clip| clip.0).collect();
    assert_eq!(selected_timeline_clips, [clip, other_clip], "list-focused Select All leaves both Timeline clips selected");

    assert_graphic_navigation_resets_range_anchor(&mut d, clip, other_clip);
    assert_grouped_layer_drag_is_one_undo_step(&mut d, clip);

    let clear = d.rect("graphics.layers.clearSelection");
    d.ok("ui.click", json!({"x": clear[0] + clear[2] / 2.0, "y": clear[1] + clear[3] / 2.0}));
    d.frames(3);
    assert!(d.harness.state().session.state.graphic_layers.is_empty(), "the accessible clear button clears a short list selection");
    d.ok("ui.panel.show", json!({"panel": "Timeline"}));
    d.frames(3);
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.frames(3);
    assert!(d.harness.state().session.state.graphic_layers.is_empty(), "Select All away from a focused Layers list is not routed back to graphic layers");

    d.exec("graphics.newShape", json!({"clip": clip, "shape": "ellipse", "position": [700, 1100], "size": [90, 90]}));
    d.exec("graphics.newShape", json!({"clip": clip, "shape": "rectangle", "position": [1000, 1100], "size": [90, 90]}));
    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    d.frames(4);
    d.reveal("graphics.layers.list");
    d.ok("ui.click", json!({"id": "graphics.layers.6"}));
    d.frames(3);
    assert_eq!(d.harness.state().session.state.graphic_layers, [6], "the longer list still selects its final row");
    let tree = craft::ui::runtime::windows::WindowHost::of(&d.harness.ctx).access_tree_view(egui::ViewportId::ROOT).expect("graphics access tree");
    let clear_node = tree.find_key("graphics.layers.clearSelection").into_iter().next().expect("named clear control");
    assert_eq!(tree.role_of(clear_node), Some(craft::ui::runtime::access::Role::BUTTON), "the blank clear region is an accessible button");
    assert!(tree.name_of(clear_node).is_some_and(|label| !label.trim().is_empty()), "the clear action has an accessible name");
    d.ok("ui.focus", json!({"id": "graphics.layers.clearSelection"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert!(d.harness.state().session.state.graphic_layers.is_empty(), "the accessible clear button clears a list with seven rows");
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

/// The value of `param` on the text layer of graphic clip `clip`, at its first frame.
fn text_param(d: &mut Driver, clip: u64, param: &str) -> Option<filmcraft_project::ParamValue> {
    let s = &d.harness.state().session;
    let (_, it) = s.active_sequence()?.find_item(filmcraft_project::ClipId(clip))?;
    let e = it.effects.iter().find(|e| e.effect == "graphic_text")?;
    Some(e.param(param)?.value_at(filmcraft_time::Tick::ZERO))
}

#[test]
fn a_click_on_the_monitor_with_the_vertical_type_tool_creates_vertical_text() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.menu.invoke", json!({"id": "tool.verticalType"}));
    d.frames(3);
    let pic = d.rect("program.picture");
    d.ok("ui.click", json!({"x": pic[0] + pic[2] * 0.3, "y": pic[1] + pic[3] * 0.3}));
    d.frames(3);
    let list = d.exec("graphics.list", json!({}));
    let clip = list["clip"].as_u64().unwrap();
    assert_eq!(text_param(&mut d, clip, "vertical").and_then(|v| v.as_bool()), Some(true));
    assert!(d.harness.state().ui.gfx_edit.is_some(), "the new layer is open for editing");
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

    {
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
        let area = d.harness.get_by_label("Saturation and brightness").rect();
        let before = color(&mut d);
        let undo0 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
        d.ok(
            "ui.drag",
            json!({
                "from": {"x": area.left() + area.width() * 0.2, "y": area.top() + area.height() * 0.2},
                "to": {"x": area.left() + area.width() * 0.8, "y": area.top() + area.height() * 0.8}, "steps": 6
            }),
        );
        d.frames(3);
        let after = color(&mut d);
        assert_ne!(after, before, "the drag changed the shadow color");
        let undo1 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
        assert_eq!(undo1, undo0 + 1, "a color drag is one undo step");
        d.exec("edit.undo", json!({}));
        assert_eq!(color(&mut d), before, "one undo restores the original color");
    }

    {
        let mut d = Driver::demo();
        d.ok("ui.set", json!({"workspace": "Captions and Graphics", "tool": "Type"}));
        d.exec("playhead.set", json!({"seconds": 2}));
        d.frames(3);
        let p = d.rect("program.picture");
        d.ok("ui.click", json!({"x": p[0] + p[2] * 0.2, "y": p[1] + p[3] * 0.35}));
        d.ok("ui.type", json!({"text": "Undo drag test"}));
        d.ok("ui.key", json!({"key": "Cmd+A"}));
        d.frames(3);
        let before = d.harness.state().session.project.clone();
        let n = d.harness.state().session.history.undo.len();
        let r = d.rect("graphics.prop.size");
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + 80.0, "y": y}, "steps": 8}));
        d.frames(3);
        assert_eq!(d.harness.state().session.history.undo.len(), n + 1);
        let after = d.harness.state().session.project.clone();
        assert_ne!(*after, *before);
        d.exec("edit.undo", json!({}));
        assert_eq!(*d.harness.state().session.project, *before);
        d.exec("edit.redo", json!({}));
        assert_eq!(*d.harness.state().session.project, *after);
    }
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
        // The picker shows the rows of one colour model, HSB at first: the user picks RGB in its model menu.
        use egui_kittest::kittest::NodeT as _;
        let model = d
            .harness
            .query_all_by_role(Role::ComboBox)
            .find(|n| n.accesskit_node().label().is_some_and(|l| l.starts_with("Color model")))
            .map(|n| n.rect().center())
            .expect("the picker's colour model menu");
        d.ok("ui.click", json!({"x": model.x, "y": model.y}));
        d.frames(3);
        let rgb = d.harness.query_all_by_label("RGB").next().map(|n| n.rect().center()).expect("RGB in the colour model menu");
        d.ok("ui.click", json!({"x": rgb.x, "y": rgb.y}));
        d.frames(3);
        let red = d.harness.get_by_role_and_label(Role::SpinButton, "Red").rect().center();
        d.ok("ui.drag", json!({"from": {"x": red.x, "y": red.y}, "to": {"x": red.x + 120.0, "y": red.y}, "steps": 4}));
        d.frames(3);
        let after = styles(&mut d);
        assert_ne!(after[0][key], before[0][key], "the {id} picker edits the selected characters");
        assert_eq!((after[0]["start"].as_u64(), after[0]["end"].as_u64()), (Some(0), Some(2)));
        assert_eq!(text_param(&mut d, clip, id), layer_before, "unselected text inherits the original colour");
        assert_eq!(d.exec("history.list", json!({}))["undo"].as_array().unwrap().len(), undo0 + 1);
        d.ok("ui.click", json!({"id": format!("graphics.prop.{id}")}));
        d.frames(3);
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
        let revision = d.harness.state().session.render_revision();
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
    d.ok("ui.set", json!({"workspace": "Captions and Graphics", "tool": "Type"}));
    d.exec("playhead.set", json!({"seconds": 2}));
    d.frames(3);
    let p = d.rect("program.picture");
    d.ok("ui.click", json!({"x": p[0] + p[2] * 0.2, "y": p[1] + p[3] * 0.35}));
    d.ok("ui.type", json!({"text": "Night Drive"}));
    let clip = d.exec("graphics.list", json!({}))["clip"].as_u64().unwrap();
    d.ok("ui.set", json!({"gfxEdit": {"clip": clip, "layer": 0, "caret": 11, "anchor": 6}}));
    d.frames(3);
    let styles = |d: &mut Driver| d.exec("graphics.list", json!({}))["layers"][0]["styles"].clone();
    for (id, key, on, off) in
        [("faux_bold", "fauxBold", json!(true), json!(false)), ("all_caps", "caps", json!(1), json!(0)), ("small_caps", "caps", json!(2), json!(0))]
    {
        d.reveal(&format!("graphics.prop.{id}"));
        d.ok("ui.click", json!({"id": format!("graphics.prop.{id}")}));
        d.frames(3);
        assert_eq!(styles(&mut d)[0][key], on, "first click styles the selection: {}", styles(&mut d));
        if id == "faux_bold" {
            let st = styles(&mut d);
            assert_eq!((st[0]["start"].clone(), st[0]["end"].clone()), (json!(6), json!(11)));
            let history = d.exec("history.list", json!({}));
            assert_eq!(history["undo"].as_array().unwrap().last().unwrap(), "Character Style");
        }
        d.ok("ui.click", json!({"id": format!("graphics.prop.{id}")}));
        d.frames(3);
        let st = styles(&mut d);
        assert_eq!((st[0]["start"].clone(), st[0]["end"].clone(), st[0][key].clone()), (json!(6), json!(11), off), "second click unstyles it: {st}");
    }

    {
        let mut d = Driver::demo();
        d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
        let r = d.exec("graphics.newText", json!({"text": "Title"}));
        let clip = r["clip"].as_u64().unwrap();
        d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
        d.frames(4);
        for id in ["faux_bold", "faux_italic", "underline", "strikethrough"] {
            let on = |d: &mut Driver| text_param(d, clip, id).and_then(|v| v.as_bool()).unwrap_or(false);
            let click = |d: &mut Driver| {
                d.reveal(&format!("graphics.prop.{id}"));
                d.ok("ui.click", json!({"id": format!("graphics.prop.{id}")}));
                d.frames(3);
            };
            assert!(!on(&mut d), "{id} starts off");
            click(&mut d);
            assert!(on(&mut d), "first click turns {id} on");
            click(&mut d);
            assert!(!on(&mut d), "second click turns {id} off");
        }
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

/// Text panel ▸ Graphics (#1487): the text of every text layer in the sequence, in timeline
/// order, searchable; the start label goes to the clip and selects the layer, and the text edits in
/// place as one undo step.
#[test]
fn the_text_panels_graphics_tab_lists_and_edits_graphic_text() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let mut clips = Vec::new();
    d.exec("sequence.settings", json!({"fps": 24, "dropFrame": false, "videoDisplay": "timecode"}));
    let rate = d.harness.state().session.sequence_rate();
    let credits_start = rate.tick_of(52);
    for (start, text) in [(credits_start, "Closing credits"), (rate.tick_of(24), "Opening title")] {
        d.exec("playhead.set", json!({"time": start.0}));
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
    let goto = format!("text.graphics.{credits}.0.goto");
    for (display, label) in [("timecode", "00:00:02:04"), ("frames", "52"), ("feet35", "3+04"), ("feet16", "1+12")] {
        d.exec("sequence.settings", json!({"videoDisplay": display}));
        d.frames(3);
        let elements = d.ok("ui.elements", json!({"prefix": &goto}));
        let lead = elements.as_array().unwrap().iter().find(|element| element["id"].as_str() == Some(goto.as_str())).expect("graphic start label");
        assert_eq!(lead["label"].as_str(), Some(label), "{display}");
    }
    // The Feet + Frames label goes to the same clip and selects its layer.
    d.ok("ui.click", json!({"id": &goto}));
    d.frames(3);
    let start = d.harness.state().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(credits)).unwrap().1.start;
    assert_eq!(start, credits_start);
    assert_eq!(d.harness.state().session.playhead(), credits_start);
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
    let center = |d: &mut Driver| row_center(d, &last_row);
    assert!(center(&mut d).is_none_or(|c| c > bottom), "the last title starts below the list");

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
    assert!(center(&mut d).is_some_and(|c| (top..bottom).contains(&c)), "selection brings the last title into view");
    assert_eq!(d.app().session.playhead(), playhead);
    assert_eq!(d.harness.ctx.memory(|m| m.focused()), focus, "following leaves keyboard focus alone");
    assert!(d.app().session.state.graphic_layers.is_empty(), "following a clip does not select a layer");
    assert_eq!(row_selected(&mut d, last, 0), Some(true), "the followed clip's row is highlighted");

    d.ok("ui.scroll", json!({"x": search[0] + 30.0, "y": (top + bottom) / 2.0, "dy": 2000.0}));
    d.frames(30);
    assert!(center(&mut d).is_none_or(|c| c > bottom), "manual scrolling stays put while selection is unchanged");
    assert!(!announced(&d), "manual scrolling does not announce again");

    d.exec("timeline.select", json!({"clips": []}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": [last]}));
    assert!(announced(&d), "selecting the clip again after a deselection announces it again");
    d.frames(30);
    assert!(center(&mut d).is_some_and(|c| (top..bottom).contains(&c)), "and brings it into view again");
}

/// The vertical centre of a Graphics row, `None` while the list has not built it (it builds only the rows near its view).
fn row_center(d: &mut Driver, row: &str) -> Option<f64> {
    d.element_rect(row).map(|r| r[1] + r[3] / 2.0)
}

/// Whether the Graphics list shows the row of `clip`'s `layer` as selected, `None` without such a row.
fn row_selected(d: &mut Driver, clip: u64, layer: impl std::fmt::Display) -> Option<bool> {
    d.find_element(&format!("text.graphics.{clip}.{layer}.row")).and_then(|row| row["selected"].as_bool())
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
    let center = row_center(&mut d, &format!("text.graphics.{newest}.0.row"));
    assert!(center.is_some_and(|c| ((search[1] + search[3])..(panel[1] + panel[3])).contains(&c)), "the newest title is in view");
}

#[test]
fn graphics_list_does_not_follow_a_row_chosen_by_editing_it() {
    let mut d = Driver::demo();
    let clips = many_titles(&mut d);
    let (panel, search) = (d.rect("panel.Text"), d.rect("text.graphics.search"));
    let (top, bottom) = (search[1] + search[3], panel[1] + panel[3]);
    let edited = clips[3];
    let edited_row = format!("text.graphics.{edited}.0.row");
    let center = |d: &mut Driver| row_center(d, &edited_row);
    d.ok("ui.click", json!({"id": format!("text.graphics.{edited}.0.text")}));
    d.frames(5);
    assert_eq!(d.app().session.state.selection, vec![filmcraft_project::ClipId(edited)], "focusing the text selects its clip");
    d.ok("ui.scroll", json!({"x": search[0] + 30.0, "y": (top + bottom) / 2.0, "dy": -2000.0}));
    d.frames(10);
    assert!(center(&mut d).is_none_or(|c| c < top), "the edited row scrolled out above the list");
    let text = follow_announcement(&mut d, edited);
    release_focus(&mut d);
    assert_eq!(announced_within(&mut d, &[&text], 5), [false], "leaving the edited row does not announce it");
    d.frames(30);
    assert!(center(&mut d).is_none_or(|c| c < top), "leaving the edited row does not scroll back to it");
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
    let center = |d: &mut Driver| row_center(d, &last_row);
    assert!(center(&mut d).is_none_or(|c| c > bottom), "the last title scrolled out below the list");
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(3);
    d.exec("timeline.select", json!({"clips": [last]}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    d.frames(30);
    assert!(center(&mut d).is_some_and(|c| (top..bottom).contains(&c)), "the clip selected again while the tab was hidden is brought into view");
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
    let center = |d: &mut Driver| row_center(d, &last_row);
    assert!(center(&mut d).is_none_or(|c| c > bottom), "the selected title scrolled out below the list");
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));
    assert_eq!(announced_within(&mut d, &[&text], 5), [false], "returning to the tab does not announce an unchanged selection");
    d.frames(30);
    assert!(center(&mut d).is_none_or(|c| c > bottom), "returning to the tab keeps the user's scroll position");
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
    let center = row_center(&mut d, &format!("text.graphics.{last}.0.row"));
    assert!(
        center.is_some_and(|c| ((search[1] + search[3])..(panel[1] + panel[3])).contains(&c)),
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
    // a selected shape layer of the clip's own selects none of its text rows
    d.exec("graphics.selectLayer", json!({"clip": title, "layers": [2]}));
    d.frames(3);
    assert_eq!(row_selected(&mut d, title, 0), Some(false));
    assert_eq!(row_selected(&mut d, title, 1), Some(false));
    // a shape-only clip selected first owns the layer selection; the text clip stays whole
    d.exec("graphics.selectLayer", json!({"clip": shape, "layers": [0]}));
    d.exec("timeline.select", json!({"clips": [title], "add": true}));
    d.frames(3);
    assert_eq!(row_selected(&mut d, title, 0), Some(true));
    assert_eq!(row_selected(&mut d, title, 1), Some(true));
}

#[test]
fn graphics_list_distinguishes_the_explicitly_selected_text_layer() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let clip = d.exec("graphics.newText", json!({"text": "First layer"}))["clip"].as_u64().unwrap();
    let second = d.exec("graphics.newText", json!({"clip": clip, "text": "Second layer"}))["layer"].as_u64().unwrap();
    d.ok("ui.click", json!({"id": "text.tab.Graphics"}));

    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [second]}));
    d.frames(3);
    assert_eq!(row_selected(&mut d, clip, 0), Some(false));
    assert_eq!(row_selected(&mut d, clip, second), Some(true));
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": []}));
    d.frames(3);
    assert_eq!(row_selected(&mut d, clip, 0), Some(true));
    assert_eq!(row_selected(&mut d, clip, second), Some(true));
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
    let catalog = craft::font_catalog::Catalog::global();
    let current = text_param(&mut d, clip, "font");
    let fam = catalog.families().iter().find(|family| current != Some(filmcraft_project::ParamValue::Text((*family).clone()))).expect("another family").clone();
    // the Text rows sit below the fold of the short panel, and a row out of view is not on the
    // screen: scroll until the Font row is there and in view
    let font_row = |d: &mut Driver| -> Option<String> {
        let rows = d.ok("ui.elements", json!({"prefix": "effectControls.text."}));
        rows.as_array().unwrap().iter().filter_map(|e| e["id"].as_str()).find(|id| id.ends_with(".font")).map(str::to_owned)
    };
    let mut found = font_row(&mut d);
    for _ in 0..10 {
        if found.as_ref().is_some_and(|id| d.rect(id)[1] < 440.0) {
            break;
        }
        d.ok("ui.scroll", json!({"x": 150.0, "y": 300.0, "dy": -120.0}));
        d.frames(2);
        found = font_row(&mut d);
    }
    let font = found.expect("font row");
    d.ok("ui.click", json!({"id": font}));
    d.frames(3);
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": fam}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert_eq!(text_param(&mut d, clip, "font"), Some(filmcraft_project::ParamValue::Text(fam.clone())), "picking a family applies it");
    // the style list follows the family
    let style_id = font.replace(".font", ".font_style");
    d.ok("ui.click", json!({"id": style_id}));
    d.frames(3);
    d.ok("ui.click", json!({"id": format!("{style_id}.option.Bold Italic")}));
    d.frames(3);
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
    d.exec("graphics.selectLayer", json!({"clip": clips[0], "layers": []}));
    assert!(d.app().session.state.graphic_layers.is_empty());
    d.exec("timeline.select", json!({"clips": [clips[1], clips[2]], "add": true, "linked": false}));
    assert_eq!(d.app().session.state.graphic_layers, [0], "adding titles exposes Font Size while the first title stays selected");
    let size = |d: &mut Driver, clip: u64| text_param(d, clip, "size").and_then(|v| v.as_f64()).unwrap();
    for selection in [[clips[0], clips[1], clips[2]], [clips[2], clips[0], clips[1]]] {
        d.exec("timeline.select", json!({"clips": selection, "linked": false}));
        d.frames(4);
        let state = &d.app().session.state;
        assert_eq!(state.selection.iter().map(|c| c.0).collect::<Vec<_>>(), selection);
        assert_eq!(state.graphic_layers, [0], "bulk Timeline selection exposes the text layer in Properties");
        let before = d.harness.state().session.project.clone();
        let n = d.harness.state().session.history.undo.len();
        d.reveal("graphics.prop.size");
        let r = d.rect("graphics.prop.size");
        let x = r[0] + r[2] / 2.0;
        let y = r[1] + r[3] / 2.0;
        d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + 80.0, "y": y}, "steps": 8}));
        d.frames(3);
        let first = size(&mut d, clips[0]);
        assert_ne!(first, 60.0, "the drag changes the first unlocked clip");
        assert_eq!(size(&mut d, clips[1]), first, "the other unlocked text clip gets the same size");
        assert_eq!(size(&mut d, clips[2]), 90.0, "the locked clip keeps its size even when shown in Properties");
        assert_eq!(d.harness.state().session.history.undo.len(), n + 1, "the bulk drag is one undo step");
        d.exec("edit.undo", json!({}));
        assert_eq!(*d.harness.state().session.project, *before, "one undo restores every clip's own size");
    }
    d.exec("timeline.select", json!({"clips": clips, "linked": false}));
    d.frames(3);
    // Font: picking a family in the drop-down sets it on every selected text clip. The drop-down
    // lists the framework's font catalog once its scan is done; the family is one it lists that
    // titles can draw as well (`filmcraft_text`), so it holds on any machine's fonts and with or
    // without the craft-fonts build input.
    let catalog = craft::font_catalog::Catalog::global();
    d.wait_until("the font catalog's scan", |_| catalog.is_ready());
    let drawn: Vec<String> = filmcraft_text::picker_families().into_iter().map(|(f, _)| f).collect();
    let current = text_param(&mut d, clips[0], "font");
    let fam = catalog
        .families()
        .iter()
        .find(|f| drawn.contains(f) && Some(filmcraft_project::ParamValue::Text((*f).clone())) != current)
        .cloned()
        .expect("another family the drop-down lists");
    d.ok("ui.click", json!({"id": "graphics.prop.font"}));
    d.frames(3);
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": fam}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    for clip in &clips[..2] {
        assert_eq!(text_param(&mut d, *clip, "font"), Some(filmcraft_project::ParamValue::Text(fam.clone())), "clip {clip} has the picked family");
    }
    assert_ne!(text_param(&mut d, clips[2], "font"), Some(filmcraft_project::ParamValue::Text(fam.clone())), "the locked clip keeps its family");
    d.exec("graphics.selectLayer", json!({"clip": clips[0], "layers": [], "preserveSelection": true}));
    d.exec("timeline.select", json!({"clips": clips, "linked": false}));
    assert!(d.app().session.state.graphic_layers.is_empty(), "an existing bulk selection keeps an explicitly cleared layer");
}

/// Switching tools ends the Pen's draft as the Pen documents: a draft of three points becomes a closed path layer
/// instead of waiting, unseen, for the Pen to come back.
#[test]
fn switching_away_from_the_pen_keeps_its_draft_as_a_path() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.exec("playhead.set", json!({"seconds": 2}));
    d.ok("ui.set", json!({"tool": "Type"}));
    d.frames(3);
    let pic = d.rect("program.picture");
    d.ok("ui.click", json!({"x": pic[0] + pic[2] * 0.2, "y": pic[1] + pic[3] * 0.2}));
    d.ok("ui.type", json!({"text": "Title"}));
    d.ok("ui.key", json!({"key": "Escape"}));
    let before = d.exec("graphics.list", json!({}))["layers"].as_array().map_or(0, Vec::len);
    d.ok("ui.set", json!({"tool": "Pen"}));
    d.frames(2);
    for (fx, fy) in [(0.3, 0.6), (0.7, 0.6), (0.5, 0.9)] {
        d.ok("ui.click", json!({"x": pic[0] + pic[2] * fx, "y": pic[1] + pic[3] * fy}));
    }
    d.ok("ui.set", json!({"tool": "Selection"}));
    d.frames(4);
    let list = d.exec("graphics.list", json!({}));
    assert_eq!(list["layers"].as_array().map_or(0, Vec::len), before + 1, "the draft became a layer: {list}");
    d.ok("ui.set", json!({"tool": "Pen"}));
    d.frames(2);
    let again = d.exec("graphics.list", json!({}));
    assert_eq!(again["layers"].as_array().map_or(0, Vec::len), before + 1, "the Pen comes back with no draft: {again}");
}
