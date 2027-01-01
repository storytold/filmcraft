//! Headless UI tests of colour features: the Color Grading panel's LUT menus and section
//! switches, Interpret Footage ▸ Color Management and the sequence colour settings, driven by
//! automation id through the control channel.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render offscreen with wgpu and write `color-*.png`.

#![allow(dead_code)]

use std::sync::Arc;

use craft::host::{Files, PickKind, Picked, ScriptedFiles};

use crate::support::{Drive, Launch, builder, demo_session, driver, with_snapshots};
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }

    fn scripted_files(&mut self) -> Arc<ScriptedFiles> {
        let files = Arc::new(ScriptedFiles::held());
        let ctx = &self.harness.ctx;
        let host = craft::host::Host::try_of_ctx(ctx).expect("host installed");
        host.with_files(files.clone()).install(ctx);
        files
    }
}

/// Select the first clip on V1 and park the playhead on it.
fn select_first_clip(d: &mut Driver) -> u64 {
    let seq = d.exec("sequence.inspect", json!({}));
    let first = seq["video"][0]["items"][0].clone();
    let clip = first["clip"].as_u64().unwrap_or_else(|| panic!("no clip: {seq}"));
    d.exec("timeline.select", json!({"clips": [clip]}));
    clip
}

fn lumetri(d: &mut Driver, clip: u64) -> Value {
    let seq = d.exec("sequence.inspect", json!({}));
    let items = seq["video"][0]["items"].as_array().unwrap().clone();
    let it = items.into_iter().find(|i| i["clip"] == clip).unwrap();
    it["effects"].as_array().unwrap().iter().find(|e| e["effect"] == "lumetri").cloned().unwrap_or(Value::Null)
}

#[test]
fn lumetri_lut_menus_and_section_switches() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.frames(3);
    let clip = select_first_clip(&mut d);
    d.exec("lumetri.setInputLut", json!({"lut": "builtin:slog3-sgamut3cine-to-rec709"}));
    d.frames(3);
    let ids = d.ids("lumetri.");
    for id in ["lumetri.input_lut", "lumetri.switch.Basic Correction", "lumetri.switch.Creative", "lumetri.switch.Vignette"] {
        assert!(ids.iter().any(|i| i == id), "{id} missing from {ids:?}");
    }
    d.click("lumetri.section.Creative");
    assert!(d.ids("lumetri.").iter().any(|i| i == "lumetri.look_lut"));
    d.snapshot("color-lumetri-panel", None);
    // clicking a section switch bypasses the section (an undoable engine command)
    d.click("lumetri.switch.Creative");
    let e = lumetri(&mut d, clip);
    assert_eq!(e["params"]["creative_on"]["value"], json!("Bool(false)"), "{e}");
    d.exec("edit.undo", json!({}));
    let e = lumetri(&mut d, clip);
    assert_eq!(e["params"]["creative_on"]["value"], json!("Bool(true)"), "{e}");
}

#[test]
fn effect_controls_lut_rows_pick_a_lut() {
    // #1123: Input LUT / Look LUT in Effect Controls were a read-only label
    let mut d = Driver::demo();
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    // maximized, so the Color Grading rows fit
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.frames(4);
    let ids = d.ids("effectControls.lumetri.input_lut");
    assert!(ids.iter().any(|i| i == "effectControls.lumetri.input_lut"), "{ids:?}");
    d.click("effectControls.lumetri.input_lut");
    d.frames(2);
    d.click("effectControls.lumetri.input_lut.lut.builtin:slog3-sgamut3cine-to-rec709");
    d.frames(2);
    let e = lumetri(&mut d, clip);
    assert_eq!(e["params"]["input_lut"]["value"], json!("Text(\"builtin:slog3-sgamut3cine-to-rec709\")"), "{e}");
    // one undo step
    d.exec("edit.undo", json!({}));
    let e = lumetri(&mut d, clip);
    assert_eq!(e["params"]["input_lut"]["value"], json!("Text(\"\")"), "{e}");
}

#[test]
fn effect_controls_wheel_rows_edit_x_and_y() {
    // #4623: Shadows / Midtones / Highlights showed `Vec2(Vec2 { x: 0.0, y: 0.0 })` as read-only text
    let mut d = Driver::demo();
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.frames(4);
    let idx = lumetri_index(&mut d, clip);
    let name = "effectControls.lumetri.wheel_shadows.name";
    // scroll the Shadows row into view, with the pointer over the Input LUT row
    let lut = d.element("effectControls.lumetri.input_lut").expect("the Input LUT row");
    let (x, y) = (lut[0] + lut[2] / 2.0, lut[1] + lut[3] / 2.0);
    for _ in 0..40 {
        if d.element(name).is_some() {
            break;
        }
        // a row scrolled out of view offers no axis to click
        let hidden = d.ids("effectControls.lumetri.wheel_shadows.");
        assert!(!hidden.iter().any(|i| i.ends_with(".x") || i.ends_with(".y")), "{hidden:?}");
        d.ok("ui.scroll", json!({"x": x, "y": y, "dy": -120.0}));
        d.frames(2);
    }
    assert!(d.element(name).is_some(), "the Shadows row is in view");
    let ids = d.ids("effectControls.lumetri.wheel_");
    for id in ["effectControls.lumetri.wheel_shadows.x", "effectControls.lumetri.wheel_shadows.y"] {
        assert!(ids.iter().any(|i| i == id), "{id} missing from {ids:?}");
    }
    let shadows = |d: &mut Driver| {
        let s = &d.harness.state().session;
        let (_, it) = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap();
        let e = it.effects.iter().find(|e| e.effect == "lumetri").unwrap();
        match e.param("wheel_shadows").unwrap().value_at(filmcraft_time::Tick::ZERO) {
            filmcraft_project::ParamValue::Vec2(v) => (v.x, v.y),
            v => panic!("wheel_shadows is {v:?}"),
        }
    };
    assert_eq!(shadows(&mut d), (0.0, 0.0));
    let type_into = |d: &mut Driver, axis: &str, text: &str| {
        d.click(&format!("effectControls.lumetri.wheel_shadows.{axis}"));
        d.ok("ui.type", json!({"text": text}));
        d.ok("ui.key", json!({"key": "Enter"}));
        d.frames(2);
    };
    let near = |(x, y): (f64, f64), (ex, ey): (f64, f64)| (x - ex).abs() < 1e-9 && (y - ey).abs() < 1e-9;
    // a typed value is set, and kept inside the wheel's −1..1
    type_into(&mut d, "x", "0.4");
    assert_eq!(shadows(&mut d), (0.4, 0.0));
    type_into(&mut d, "y", "-3");
    // (0.4, −1) is past the wheel's unit disc: scaled back onto its edge
    let len = 0.4f64.hypot(1.0);
    let v = shadows(&mut d);
    assert!(near(v, (0.4 / len, -1.0 / len)), "{v:?}");
    // a diagonal edit: X to 1, then Y to 1, ends on the edge of the disc, not at length √2
    d.exec("edit.undo", json!({}));
    d.frames(2);
    type_into(&mut d, "x", "1");
    assert_eq!(shadows(&mut d), (1.0, 0.0));
    type_into(&mut d, "y", "1");
    let diag = shadows(&mut d);
    let h = std::f64::consts::FRAC_1_SQRT_2;
    assert!(near(diag, (h, h)), "{diag:?}");
    let set_shadows = |d: &mut Driver, (x, y): (f64, f64)| {
        d.exec("effects.setParam", json!({"clip": clip, "effect": idx, "param": "wheel_shadows", "value": [x, y]}));
        d.frames(2);
    };
    let step_x_up = |d: &mut Driver| {
        d.ok("ui.key", json!({"key": "Up"}));
        d.frames(2);
    };
    // Up to X's limit scales the pair onto the disc: the open field follows, so the next Up is a
    // step from what is stored, not the limit asked for again
    set_shadows(&mut d, (0.99, 0.5));
    d.click("effectControls.lumetri.wheel_shadows.x");
    step_x_up(&mut d);
    let first = shadows(&mut d);
    step_x_up(&mut d);
    let second = shadows(&mut d);
    assert!(second.0 > first.0 && second.0 - first.0 < 0.01 && second.1 < first.1, "{first:?} {second:?}");
    d.ok("ui.key", json!({"key": "Enter"}));
    assert_eq!(shadows(&mut d), second, "leaving the field applies nothing again");
    // an X that already reads 1.00 has no step up left, though the stored value only rounds to it
    set_shadows(&mut d, (0.996, 0.089));
    d.click("effectControls.lumetri.wheel_shadows.x");
    step_x_up(&mut d);
    assert_eq!(shadows(&mut d), (0.996, 0.089));
    d.ok("ui.key", json!({"key": "Enter"}));
    set_shadows(&mut d, diag);
    // the Color Grading panel's wheel shows that offset and leaves it as it is
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.frames(3);
    let sections = d.ids("lumetri.section.");
    assert!(sections.iter().any(|i| i == "lumetri.section.Color Wheels & Match"), "{sections:?}");
    d.click("lumetri.section.Color Wheels & Match");
    d.frames(3);
    assert_eq!(shadows(&mut d), diag);
}

#[test]
fn effect_controls_number_steps_and_commits_apply_once() {
    // #4623, ported from the hot-number tests to the shared number field: leaving a field after a
    // step applies nothing again, a step at the limit leaves the value at the limit, and text typed
    // by hand is a new edit, also when it reads as shown
    let mut d = Driver::demo();
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.frames(4);
    let idx = lumetri_index(&mut d, clip);
    let field = "effectControls.lumetri.exposure";
    assert!(d.element(field).is_some(), "{:?}", d.ids("effectControls.lumetri.e"));
    let exposure = |d: &mut Driver| {
        let s = &d.harness.state().session;
        let (_, it) = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap();
        let e = it.effects.iter().find(|e| e.effect == "lumetri").unwrap();
        match e.param("exposure").unwrap().value_at(filmcraft_time::Tick::ZERO) {
            filmcraft_project::ParamValue::Float(v) => v,
            v => panic!("exposure is {v:?}"),
        }
    };
    let steps = |d: &mut Driver| d.harness.state().session.history.undo.len();
    let set = |d: &mut Driver, v: f64| {
        d.exec("effects.setParam", json!({"clip": clip, "effect": idx, "param": "exposure", "value": v}));
        d.frames(2);
    };
    let key = |d: &mut Driver, k: &str| {
        d.ok("ui.key", json!({"key": k}));
        d.frames(2);
    };
    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;

    // a step, then Enter: the step was applied once; leaving the field is not a new edit
    set(&mut d, 2.5);
    let before = steps(&mut d);
    d.click(field);
    key(&mut d, "Up");
    key(&mut d, "Enter");
    assert!(near(exposure(&mut d), 2.6), "{}", exposure(&mut d));
    assert_eq!(steps(&mut d), before + 1);

    // Right puts the caret at the end, where Delete removes nothing: still one edit
    let before = steps(&mut d);
    d.click(field);
    key(&mut d, "Up");
    key(&mut d, "Right");
    key(&mut d, "Delete");
    key(&mut d, "Enter");
    assert!(near(exposure(&mut d), 2.7), "{}", exposure(&mut d));
    assert_eq!(steps(&mut d), before + 1, "Delete at the end of the text is not a new edit");

    // 2.54 shows as 2.5: leaving that text alone keeps the value, typing 2.5 over it sets 2.5
    set(&mut d, 2.54);
    d.click(field);
    key(&mut d, "Enter");
    assert!(near(exposure(&mut d), 2.54), "{}", exposure(&mut d));
    d.click(field);
    d.ok("ui.type", json!({"text": "2.5"}));
    key(&mut d, "Enter");
    assert!(near(exposure(&mut d), 2.5), "{}", exposure(&mut d));

    // at the limit: only the first step changes the value
    set(&mut d, 4.9);
    d.click(field);
    key(&mut d, "Up");
    key(&mut d, "Up");
    key(&mut d, "Enter");
    assert!(near(exposure(&mut d), 5.0), "{}", exposure(&mut d));
    // typed past the limit, then stepped: the text goes back to the limit, which is the value
    d.click(field);
    d.ok("ui.type", json!({"text": "99"}));
    key(&mut d, "Up");
    key(&mut d, "Enter");
    assert!(near(exposure(&mut d), 5.0), "{}", exposure(&mut d));
}

#[test]
fn effect_controls_lut_browse_imports_and_sets_in_one_undo_step() {
    // Browse… imports the picked file into the LUT library and sets the row; one undo takes both back
    let dir = std::env::temp_dir().join(format!("fc-lut-browse-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("swap.cube");
    let mut cube = String::from("LUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                cube.push_str(&format!("{b} {g} {r}\n"));
            }
        }
    }
    std::fs::write(&path, cube).unwrap();
    let mut d = Driver::demo();
    let files = d.scripted_files();
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.frames(4);
    let luts = |d: &mut Driver| d.harness.state().session.project.luts.len();
    let before = luts(&mut d);
    d.click("effectControls.lumetri.input_lut");
    d.frames(2);
    // Browse… is the list's last entry, below the LUTs; the list is taller than the room beside the row (as in
    // production at this size), so the wheel over it scrolls Browse… into view first
    assert!(d.has("effectControls.lumetri.input_lut.lut.none"), "the LUT list is open");
    let over = d.expect_rect("effectControls.lumetri.input_lut.lut.none");
    for _ in 0..20 {
        if d.has("effectControls.lumetri.input_lut.browse") {
            break;
        }
        d.ok("ui.scroll", json!({"x": over[0] + over[2] / 2.0, "y": over[1] + over[3] / 2.0, "dy": -120.0}));
        d.frames(2);
    }
    d.click("effectControls.lumetri.input_lut.browse");
    let requests = files.requests();
    assert_eq!(requests.len(), 1, "one file picker: {requests:?}");
    assert_eq!(requests[0].kind, PickKind::Open, "it opens an existing file");
    let offered: Vec<&str> = requests[0].filters.iter().flat_map(|f| f.extensions.iter().map(String::as_str)).collect();
    assert!(["cube", "3dl"].iter().all(|ext| offered.contains(ext)), "it offers the LUT formats: {offered:?}");
    files.answer_next(Picked::Paths(vec![path.clone()])).unwrap();
    d.frames(6);
    let status = d.harness.state().ui.status.clone();
    assert_eq!(luts(&mut d), before + 1, "imported into the LUT library: {status}");
    let e = lumetri(&mut d, clip);
    assert!(e["params"]["input_lut"]["value"].as_str().is_some_and(|v| v.contains("lib:")), "{e}");
    d.exec("edit.undo", json!({}));
    assert_eq!(luts(&mut d), before, "one undo removes the import too");
    let e = lumetri(&mut d, clip);
    assert_eq!(e["params"]["input_lut"]["value"], json!("Text(\"\")"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lumetri_curves_grow_with_the_panel() {
    // #1658: the RGB curve kept 260 px in a wide panel
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.frames(3);
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.click("lumetri.section.Curves");
    d.frames(3);
    let before = d.element("lumetri.curve.curve_luma").expect("the luma curve is shown");
    d.ok("ui.set", json!({"focused": "LumetriColor"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.frames(3);
    let after = d.element("lumetri.curve.curve_luma").expect("the luma curve is shown");
    assert!(after[2] > before[2], "curve widths before {before:?}, after {after:?}");
}

#[test]
fn interpret_footage_and_sequence_color_dialogs_and_hdr_scopes() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.frames(3);
    let clip = select_first_clip(&mut d);
    let seq = d.exec("sequence.inspect", json!({}));
    let item = seq["video"][0]["items"].as_array().unwrap().iter().find(|i| i["clip"] == clip).unwrap()["item"].clone();
    let original_space = d.exec("sequence.colorSettings", json!({}))["workingSpace"].clone();
    let original_override = d.exec("media.colorInfo", json!({"item": item}))["override"].clone();
    // Clip ▸ Modify ▸ Interpret Footage… opens the dialog (no params)
    let r = d.ok("ui.menu.invoke", json!({"id": "clip.interpretFootage"}));
    assert_eq!(r["dialog"], "interpretFootage");
    d.frames(3);
    d.click("colorDialog.space.slog3-sgamut3cine");
    d.snapshot("color-interpret-footage", None);
    d.click("colorDialog.ok");
    let info = d.exec("media.colorInfo", json!({"item": item}));
    assert_eq!(info["override"], "slog3-sgamut3cine", "{info}");
    // Sequence ▸ Color Management…: Rec. 2100 PQ
    let r = d.ok("ui.menu.invoke", json!({"id": "sequence.colorSettings"}));
    assert_eq!(r["dialog"], "sequenceColor");
    d.frames(3);
    d.click("colorDialog.working.rec2100-pq");
    d.snapshot("color-sequence-settings", None);
    d.click("colorDialog.ok");
    let st = d.exec("sequence.colorSettings", json!({}));
    assert_eq!(st["workingSpace"], "rec2100-pq");
    // the scopes switch to the HDR waveform (cd/m², PQ scale)
    d.ok("ui.panel.show", json!({"panel": "LumetriScopes"}));
    // (the HDR render runs on the scope worker; the waveform appears when it is done)
    d.wait_for("scopes.hdrWaveform");
    // the program slot's own result, so a texture job on the worker cannot satisfy it
    assert_eq!(filmcraft_ui_egui::panels::scopes::worker_signal_pq(d.app(), "program"), Some(true), "the HDR scope render ran on the scope worker");
    d.snapshot("color-hdr-scopes", None);
    // undo the working space and the interpretation
    d.exec("edit.undo", json!({}));
    let st = d.exec("sequence.colorSettings", json!({}));
    assert_eq!(st["workingSpace"], original_space, "one undo restores the working space");
    let info = d.exec("media.colorInfo", json!({"item": item}));
    assert_eq!(info["override"], "slog3-sgamut3cine", "the interpretation is still applied");
    d.exec("edit.undo", json!({}));
    let info = d.exec("media.colorInfo", json!({"item": item}));
    assert_eq!(info["override"], original_override, "{info}");
}

#[test]
fn apply_match_from_the_color_wheels_section() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.frames(3);
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.frames(2);
    d.click("lumetri.section.Color Wheels & Match");
    for id in ["lumetri.match.reference", "lumetri.match.faceDetection", "lumetri.match.apply"] {
        assert!(d.ids("lumetri.match").iter().any(|i| i == id), "{id} missing");
    }
    // The Reference field is a box as wide as its timecode, as production's, not a field across the panel. (The
    // section's own key names its header disclosure, so the panel is the measure.)
    let field = d.expect_rect("lumetri.match.reference");
    let panel = d.expect_rect("panel.LumetriColor");
    assert!(field[2] < panel[2] / 2.0, "the Reference field ({}) is narrower than half the panel ({})", field[2], panel[2]);
    // reference: a frame of the last V1 clip (another shot), typed into the field
    let seq = d.exec("sequence.inspect", json!({}));
    let last = seq["video"][0]["items"].as_array().unwrap().last().unwrap().clone();
    let frame = last["startFrame"].as_i64().unwrap() + last["durationFrames"].as_i64().unwrap() / 2;
    let r = d.exec("lumetri.applyMatch", json!({"referenceFrame": frame}));
    assert!(r["distanceAfter"].as_f64().unwrap() < r["distanceBefore"].as_f64().unwrap(), "{r}");
    d.frames(4);
    d.snapshot("color-apply-match", None);
    let e = lumetri(&mut d, clip);
    assert!(e["params"]["wheel_highlights"]["value"].as_str().unwrap() != "Vec2(Vec2 { x: 0.0, y: 0.0 })", "{e}");
    // the button runs the same command (here with the default reference inside the clip: refused, reported in the status line)
    d.click("lumetri.match.apply");
    let ui = d.ok("ui.inspect", json!({}));
    assert!(ui.to_string().contains("reference frame is inside"), "{ui}");
}

impl Driver {
    /// Run frames until `id` is on screen (work done off the UI pass, such as the scopes).
    fn wait_for(&mut self, id: &str) {
        for _ in 0..400 {
            if self.ids(id).iter().any(|i| i == id) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            self.frames(1);
        }
        panic!("{id} never appeared: {:?}", self.ids(id.split('.').next().unwrap_or(id)));
    }
}

#[test]
fn hdr_lumetri_controls_hsl_refine_and_comparison_view() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.frames(3);
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.frames(3);
    // SDR sequence: no HDR controls
    assert!(d.ids("lumetri.param.hdr_white").is_empty());
    // a Rec. 2100 PQ sequence: Basic Correction ▸ HDR White / HDR Specular, Curves ▸ HDR Range
    d.exec("sequence.colorSettings", json!({"workingSpace": "rec2100-pq"}));
    d.frames(3);
    for id in ["lumetri.param.hdr_white", "lumetri.param.hdr_specular"] {
        assert!(!d.ids(id).is_empty(), "{id} missing: {:?}", d.ids("lumetri."));
    }
    d.click("lumetri.section.Curves");
    assert!(!d.ids("lumetri.param.curves_hdr_range").is_empty());
    d.snapshot("color-lumetri-hdr", None);
    // clicking on the HDR White slider's track, away from its thumb, sets it (an undoable engine edit)
    let r = d.element("lumetri.param.hdr_white.track").unwrap();
    d.ok("ui.click", json!({"x": r[0] + r[2] * 0.6, "y": r[1] + r[3] / 2.0}));
    d.frames(3);
    let e = lumetri(&mut d, clip);
    assert_ne!(e["params"]["hdr_white"]["value"], json!("Float(1000.0)"), "{e}");
    // HSL Secondary ▸ Refine (fold Basic Correction and Curves so the section is on screen)
    d.click("lumetri.section.Curves");
    d.click("lumetri.section.Basic Correction");
    d.click("lumetri.section.HSL Secondary");
    for id in ["lumetri.param.hsl_denoise", "lumetri.param.hsl_blur"] {
        assert!(!d.ids(id).is_empty(), "{id} missing");
    }
    d.snapshot("color-lumetri-hsl-refine", None);
    // Color Match ▸ Comparison View toggles the Program monitor's Comparison View; Apply Match
    // then uses its reference frame
    d.click("lumetri.section.Color Wheels & Match");
    d.click("lumetri.match.comparisonView");
    assert_eq!(d.app().ui.program.display_mode(), Some(filmcraft_ui_egui::state::DisplayMode::Comparison));
    assert!(!d.ids("program.compare.reference").is_empty());
    let seq = d.exec("sequence.inspect", json!({}));
    let last = seq["video"][0]["items"].as_array().unwrap().last().unwrap().clone();
    let frame = last["startFrame"].as_i64().unwrap() + last["durationFrames"].as_i64().unwrap() / 2;
    let rate = d.app().session.sequence_rate();
    d.app().ui.program.compare_ref = Some(rate.tick_of(frame).0);
    d.frames(3);
    d.snapshot("color-comparison-view", None);
    d.click("lumetri.match.apply");
    let e = lumetri(&mut d, clip);
    assert!(e["params"]["wheel_highlights"]["value"].as_str().unwrap() != "Vec2(Vec2 { x: 0.0, y: 0.0 })", "matched to the comparison reference: {e}");
    d.click("lumetri.match.comparisonView");
    assert_ne!(d.app().ui.program.display_mode(), Some(filmcraft_ui_egui::state::DisplayMode::Comparison));
}

#[test]
fn lumetri_presets_in_the_effects_panel() {
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "Effects"}));
    d.frames(3);
    let clip = select_first_clip(&mut d);
    d.click("effects.folder.Lumetri Presets");
    d.click("effects.folder.Lumetri Presets/Monochrome");
    let rows = d.ids("effects.lumetriPreset.");
    assert!(rows.iter().any(|r| r == "effects.lumetriPreset.Neutral Mono"), "{rows:?}");
    // double-click a preset row: Color Grading configured as the preset on the selected clip
    d.ok("ui.click", json!({"id": "effects.lumetriPreset.Neutral Mono", "button": "right"}));
    d.frames(3);
    d.click("effects.presetMenu.apply");
    let e = lumetri(&mut d, clip);
    assert_eq!(e["params"]["saturation"]["value"], json!("Float(0.0)"), "{e}");
    d.exec("edit.undo", json!({}));
    // maximized (wide) panel: the folder's thumbnail grid next to the tree
    d.app().ui.keys.maximized = Some(filmcraft_ui_egui::dock::PanelKind::Effects);
    d.frames(4);
    assert!(!d.ids("effects.presetGrid").is_empty(), "no grid: {:?}", d.ids("effects."));
    let cells = d.ids("effects.presetGrid.");
    assert!(cells.iter().any(|c| c == "effects.presetGrid.Sepia Tone"), "{cells:?}");
    d.click("effects.folder.Lumetri Presets/Cinematic");
    let cells = d.ids("effects.presetGrid.");
    assert!(cells.iter().any(|c| c == "effects.presetGrid.Golden Dusk"), "{cells:?}");
    d.snapshot("color-lumetri-presets-grid", None);
    d.ok("ui.click", json!({"id": "effects.presetGrid.Golden Dusk", "button": "right"}));
    d.frames(3);
    d.click("effects.presetMenu.apply");
    let e = lumetri(&mut d, clip);
    assert_eq!(e["params"]["temperature"]["value"], json!("Float(35.0)"), "{e}");
}

#[test]
fn lumetri_presets_drag_onto_a_timeline_clip() {
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "Effects"}));
    d.frames(3);
    // the first clip is selected; the preset is dropped on the second, which gets it alone
    let selected = select_first_clip(&mut d);
    let seq = d.exec("sequence.inspect", json!({}));
    let target = seq["video"][0]["items"][1]["clip"].as_u64().unwrap_or_else(|| panic!("no second clip: {seq}"));
    d.click("effects.folder.Lumetri Presets");
    d.click("effects.folder.Lumetri Presets/Monochrome");
    d.frames(2);
    assert!(d.element(&format!("timeline.clip.{target}")).is_some(), "target clip not on screen");
    d.ok("ui.drag", json!({"from": {"id": "effects.lumetriPreset.Neutral Mono"}, "to": {"id": format!("timeline.clip.{target}")}, "steps": 8}));
    d.frames(3);
    let e = lumetri(&mut d, target);
    assert_eq!(e["params"]["saturation"]["value"], json!("Float(0.0)"), "dropped preset on the target clip: {e}");
    assert_eq!(lumetri(&mut d, selected), Value::Null, "the selected clip it was not dropped on is untouched");
    // one undo step removes it again
    d.exec("edit.undo", json!({}));
    assert_eq!(lumetri(&mut d, target), Value::Null);
}

/// #1910: Project panel ▸ right-click one of several selected clips ▸ Interpret Footage… sets the
/// colour space of every selected clip in one undo step; a clip right-clicked outside the
/// selection is interpreted alone.
#[test]
fn interpret_footage_from_the_item_menu_takes_the_whole_selection() {
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.exec("project.view.set", json!({"view": "list"}));
    let wav: std::sync::Arc<[u8]> = filmcraft_engine::previews::write_wav_f32(&[0.0; 9_600], 48_000).into();
    let media: Vec<u64> = ["/takes/a.wav", "/takes/b.wav", "/takes/c.wav"]
        .iter()
        .map(|n| filmcraft_engine::commands::import_bytes(&mut d.harness.state_mut().session, n, wav.clone(), None).unwrap().0)
        .collect();
    let (a, b, c) = (media[0], media[1], media[2]);
    d.exec("project.select", json!({"items": [a, b]}));
    d.frames(4);
    let over = |d: &mut Driver, item: u64| -> Value { d.exec("media.colorInfo", json!({"item": item}))["override"].clone() };
    let before = [over(&mut d, a), over(&mut d, b), over(&mut d, c)];
    // right-click the second of the two selected clips
    d.ok("ui.click", json!({"id": format!("project.item.{b}"), "button": "right"}));
    d.frames(3);
    d.click("project.itemMenu.interpretFootage");
    d.frames(3);
    d.click("colorDialog.space.slog3-sgamut3cine");
    d.click("colorDialog.ok");
    assert_eq!(over(&mut d, a), json!("slog3-sgamut3cine"));
    assert_eq!(over(&mut d, b), json!("slog3-sgamut3cine"));
    assert_eq!(over(&mut d, c), before[2], "an unselected clip is untouched");
    // one undo step reverts both
    d.exec("edit.undo", json!({}));
    assert_eq!([over(&mut d, a), over(&mut d, b)], [before[0].clone(), before[1].clone()]);
    // right-click a clip outside the selection: only that one
    d.ok("ui.click", json!({"id": format!("project.item.{c}"), "button": "right"}));
    d.frames(3);
    d.click("project.itemMenu.interpretFootage");
    d.frames(3);
    d.click("colorDialog.space.slog3-sgamut3cine");
    d.click("colorDialog.ok");
    assert_eq!(over(&mut d, c), json!("slog3-sgamut3cine"));
    assert_eq!(over(&mut d, a), before[0]);
}
/// #2682: a curve point dragged in Color Grading is one undo step: Cmd+Z puts the curve back, and
/// Cmd+Shift+Z brings the edit back.
#[test]
fn a_dragged_lumetri_curve_point_undoes_and_redoes() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.frames(3);
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.frames(3);
    d.click("lumetri.section.Curves");
    d.frames(2);
    let curve = |d: &mut Driver| {
        let q = d.app().session.active_sequence().unwrap().clone();
        let (_, it) = q.find_item(filmcraft_project::ClipId(clip)).unwrap();
        let e = it.effects.iter().find(|e| e.effect == "lumetri").unwrap();
        e.param("curve_luma").and_then(|p| p.value.as_curve().map(|c| c.to_vec())).unwrap_or_default()
    };
    let before = curve(&mut d);
    let r = d.element("lumetri.curve.curve_luma").expect("the luma curve has an automation element");
    // from the middle of the curve up a quarter of its height: a new point, dragged
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x, "y": y - r[3] * 0.25}, "steps": 6}));
    d.frames(3);
    let edited = curve(&mut d);
    assert_ne!(edited, before, "the drag changed the curve");
    d.ok("ui.key", json!({"key": "Cmd+Z"}));
    d.frames(3);
    assert_eq!(curve(&mut d), before, "Cmd+Z puts the curve back: {}", d.app().ui.status);
    d.ok("ui.key", json!({"key": "Cmd+Shift+Z"}));
    d.frames(3);
    assert_eq!(curve(&mut d), edited, "Cmd+Shift+Z brings the edit back");
    // a second drag is a step of its own: one Cmd+Z takes back that one only
    let (x2, y2) = (r[0] + r[2] * 0.25, r[1] + r[3] * 0.75);
    d.ok("ui.drag", json!({"from": {"x": x2, "y": y2}, "to": {"x": x2, "y": y2 + r[3] * 0.1}, "steps": 6}));
    d.frames(3);
    let twice = curve(&mut d);
    assert_ne!(twice, edited);
    d.ok("ui.key", json!({"key": "Cmd+Z"}));
    d.frames(3);
    assert_eq!(curve(&mut d), edited, "one Cmd+Z undoes the second drag only");
}

/// Dragging one curve point keeps the stored coordinates of the points the drag left alone, finer than the graph's
/// whole levels.
#[test]
fn a_curve_drag_keeps_the_untouched_points_as_stored() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.frames(3);
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    let index = d
        .app()
        .session
        .active_sequence()
        .unwrap()
        .find_item(filmcraft_project::ClipId(clip))
        .unwrap()
        .1
        .effects
        .iter()
        .position(|e| e.effect == "lumetri")
        .unwrap();
    let fine = [0.2344_f32, 0.7654_f32];
    d.exec("effects.setParam", json!({"clip": clip, "effect": index, "param": "curve_luma", "value": [[0.0, 0.0], fine, [1.0, 1.0]]}));
    d.frames(3);
    d.click("lumetri.section.Curves");
    d.frames(2);
    let curve = |d: &mut Driver| {
        let q = d.app().session.active_sequence().unwrap().clone();
        let (_, it) = q.find_item(filmcraft_project::ClipId(clip)).unwrap();
        let e = it.effects.iter().find(|e| e.effect == "lumetri").unwrap();
        e.param("curve_luma").and_then(|p| p.value.as_curve().map(|c| c.to_vec())).unwrap_or_default()
    };
    let before = curve(&mut d);
    let r = d.element("lumetri.curve.curve_luma").expect("the luma curve has an automation element");
    // a new point near the top right, dragged: the fine point is not under it
    let (x, y) = (r[0] + r[2] * 0.75, r[1] + r[3] * 0.25);
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x, "y": y + r[3] * 0.1}, "steps": 6}));
    d.frames(3);
    let edited = curve(&mut d);
    assert_ne!(edited, before, "the drag changed the curve");
    assert!(edited.contains(&fine), "the untouched point keeps its stored coordinates: {edited:?}");
}

#[test]
fn lumetri_panel_menu_offers_export_cube() {
    // #4127: the Color Grading panel menu has Export .cube… for the selected clip's grade
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.frames(3);
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.exec("effects.setParam", json!({"clip": clip, "effect": "lumetri", "param": "exposure", "value": 0.7}));
    d.frames(3);
    d.click("panel.menu.LumetriColor");
    assert!(d.element("panel.menu.LumetriColor.exportCube").is_some(), "Export .cube… is in the panel menu");
    // with a path the menu command exports straight away; without one it asks where (a save dialog)
    let path = std::env::temp_dir().join(format!("filmcraft-ui-grade-{}.cube", std::process::id()));
    let r = d.ok("ui.menu.invoke", json!({"id": "lumetri.exportCube", "params": {"path": path.to_string_lossy(), "size": 9}}));
    assert_eq!(r["size"], 9, "{r}");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("LUT_3D_SIZE 9"), "{text}");
    std::fs::remove_file(&path).ok();
}

/// An explicit clip does not require a timeline selection when the save dialog is opened.
#[test]
fn export_cube_dialog_honours_an_explicit_clip_without_a_selection() {
    let mut d = Driver::demo();
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.harness.state_mut().session.state.selection.clear();
    let path = std::env::temp_dir().join(format!("filmcraft-explicit-grade-{}.cube", std::process::id()));
    let files = d.scripted_files();
    let result = d.ok("ui.menu.invoke", json!({"id": "lumetri.exportCube", "params": {"clip": clip, "size": 9}}));
    assert_eq!(result["dialog"], "open", "{result}");
    files.answer_next(Picked::Saved { path: path.clone(), file_type: None }).unwrap();
    d.frames(6);
    assert!(std::fs::read_to_string(&path).unwrap().contains("LUT_3D_SIZE 9"));
    std::fs::remove_file(&path).unwrap();
}

/// The panel menu's Export .cube… follows the clip the Lumetri panel shows (the first selected
/// video clip), not another selected clip with Lumetri, and the status names what the LUT leaves out.
#[test]
fn panel_export_cube_uses_the_shown_clip_and_names_what_is_left_out() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.frames(3);
    let seq = d.exec("sequence.inspect", json!({}));
    let items = seq["video"][0]["items"].as_array().unwrap().clone();
    let (a, b) = (items[0]["clip"].as_u64().unwrap(), items[1]["clip"].as_u64().unwrap());
    d.exec("effects.apply", json!({"clips": [a, b], "effect": "lumetri"}));
    d.exec("timeline.select", json!({"clips": [a, b]}));
    let shown = d.harness.state().session.state.selection[0].0;
    let other = if shown == a { b } else { a };
    let toggle = |d: &mut Driver, clip: u64| {
        let idx = lumetri_index(d, clip);
        d.exec("effects.toggleEnabled", json!({"clip": clip, "index": idx}));
    };
    // the shown clip's Lumetri is off, the other selected clip's is on: nothing to export
    toggle(&mut d, shown);
    d.frames(3);
    d.click("panel.menu.LumetriColor");
    let entry = d.ok("ui.elements", json!({"prefix": "panel.menu.LumetriColor.exportCube"}));
    assert_eq!(entry[0]["enabled"], json!(false), "{entry}");
    // now the shown clip has an enabled Lumetri with a vignette, the other clip has none enabled
    toggle(&mut d, shown);
    toggle(&mut d, other);
    d.exec("effects.setParam", json!({"clip": shown, "effect": "lumetri", "param": "vignette_amount", "value": -2.0}));
    let path = std::env::temp_dir().join(format!("filmcraft-shown-grade-{}.cube", std::process::id()));
    let files = d.scripted_files();
    d.frames(3);
    // the open menu follows the change
    let entry = d.ok("ui.elements", json!({"prefix": "panel.menu.LumetriColor.exportCube"}));
    assert_eq!(entry[0]["enabled"], json!(true), "{entry}");
    d.click("panel.menu.LumetriColor.exportCube");
    files.answer_next(Picked::Saved { path: path.clone(), file_type: None }).unwrap();
    d.frames(6);
    let status = d.harness.state().ui.status.clone();
    assert!(std::fs::read_to_string(&path).unwrap().contains("LUT_3D_SIZE"), "{status}");
    std::fs::remove_file(&path).unwrap();
    assert!(status.contains(&*path.to_string_lossy()) && status.contains("Vignette"), "{status}");
}

/// The index of the Lumetri Color effect on `clip`.
fn lumetri_index(d: &mut Driver, clip: u64) -> usize {
    let seq = d.exec("sequence.inspect", json!({}));
    let items = seq["video"][0]["items"].as_array().unwrap().clone();
    let it = items.into_iter().find(|i| i["clip"] == clip).unwrap();
    it["effects"].as_array().unwrap().iter().position(|e| e["effect"] == "lumetri").unwrap()
}

/// The mean RGB of the Program frame the Video Scopes panel last measured.
fn scope_mean(d: &mut Driver) -> Option<[f32; 3]> {
    scope_measure(d).map(|(_, m)| m)
}

/// The revision of the Program frame the Video Scopes panel last measured, and its mean RGB.
fn scope_measure(d: &mut Driver) -> Option<(u64, [f32; 3])> {
    let (k, s) = filmcraft_ui_egui::panels::scopes::worker_signal(d.app(), "program")?;
    let n = s.rgb.len().max(1) as f32;
    let sum = s.rgb.iter().fold([0.0f32; 3], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2]]);
    Some((k.revision, [sum[0] / n, sum[1] / n, sum[2] / n]))
}

/// How long to wait for the frame workers (their own threads; slow when the suite runs in parallel).
const FRAME_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// Step the UI until `done` or [`FRAME_WAIT`].
fn settle(d: &mut Driver, mut done: impl FnMut(&mut Driver) -> bool) -> bool {
    let t0 = std::time::Instant::now();
    while t0.elapsed() < FRAME_WAIT {
        d.frames(1);
        if done(d) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

fn moved(a: [f32; 3], b: [f32; 3]) -> bool {
    (a[0] - b[0]).abs() + (a[1] - b[1]).abs() + (a[2] - b[2]).abs() > 0.01
}

/// #4567: dragging a colour wheel makes a revision per UI pass, so the scopes' frame for the
/// current revision is never ready while the mouse moves. The scopes now measure the newest frame
/// rendered for a recent revision (as the Program monitor shows it) instead of freezing on the
/// picture from before the drag until the mouse is released.
#[test]
fn scopes_follow_a_dragged_color_wheel() {
    use egui::{Event, Modifiers, PointerButton, vec2};
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.ok("ui.panel.show", json!({"panel": "LumetriScopes"}));
    d.frames(3);
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.frames(2);
    d.click("lumetri.section.Color Wheels & Match");
    d.frames(3);
    // the scopes measure the ungraded frame at this revision
    let rev = d.app().session.render_revision();
    assert!(
        settle(&mut d, |d| d.app().session.render_revision() == rev && scope_measure(d).is_some_and(|(r, _)| r == rev)),
        "no scope signal at revision {rev}"
    );
    let before = scope_mean(&mut d).unwrap();
    let r = d.element("lumetri.wheel.wheel_midtones").expect("midtones wheel");
    let c = egui::pos2(r[0] + r[2] / 2.0 + 6.0, r[1] + r[3] / 2.0);
    let reach = r[2] / 2.0 - 16.0;
    d.harness.event(Event::PointerMoved(c));
    d.frames(1);
    d.harness.event(Event::PointerButton { pos: c, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    d.frames(1);
    // keep adjusting (a new value, so a new revision, on every pass) without letting go
    let mut followed = false;
    let t0 = std::time::Instant::now();
    for i in 0usize.. {
        if t0.elapsed() > FRAME_WAIT {
            break;
        }
        let p = c + if i % 2 == 0 { vec2(0.0, reach) } else { vec2(-reach, reach * 0.5) };
        d.harness.event(Event::PointerMoved(p));
        d.frames(1);
        // a scope update for the first edit must not end the drag before the wheel has had the
        // edits the assertion below counts, so the revision threshold is part of the exit too
        let edited = d.app().session.render_revision() > rev + 2;
        if edited && scope_mean(&mut d).is_some_and(|m| moved(m, before)) {
            followed = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(d.app().session.render_revision() > rev + 2, "the drag did not edit the wheel");
    assert!(followed, "the scopes kept the pre-drag frame for the whole drag");
    d.harness.event(Event::PointerButton { pos: c, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    d.frames(2);
    let e = lumetri(&mut d, clip);
    assert!(e["params"]["wheel_midtones"]["value"].as_str().unwrap() != "Vec2(Vec2 { x: 0.0, y: 0.0 })", "{e}");
}

#[test]
fn sequence_color_form_closes_when_the_active_sequence_changes() {
    let mut d = Driver::demo();
    d.frames(3);
    let first = d.app().session.state.active_sequence.map(|q| q.0).expect("an active sequence");
    let before = d.exec("sequence.colorSettings", json!({}))["workingSpace"].clone();
    let r = d.ok("ui.menu.invoke", json!({"id": "sequence.colorSettings"}));
    assert_eq!(r["dialog"], "sequenceColor");
    d.frames(3);
    d.click("colorDialog.working.rec2100-pq");
    // another sequence becomes active while the form is open
    let second = d.exec("file.newSequence", json!({"name": "Second"}))["sequence"].clone();
    d.exec("sequence.open", json!({"item": second}));
    d.frames(3);
    assert!(!d.has("colorDialog.ok"), "the form closed with its sequence");
    let st = d.exec("sequence.colorSettings", json!({}));
    assert_ne!(st["workingSpace"], "rec2100-pq", "the second sequence kept its settings: {st}");
    d.exec("sequence.open", json!({"item": first}));
    let st = d.exec("sequence.colorSettings", json!({}));
    assert_eq!(st["workingSpace"], before, "{st}");
}

#[test]
fn effect_controls_lut_browse_skips_a_slot_another_effect_took() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("swap.cube");
    let mut cube = String::from("LUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                cube.push_str(&format!("{b} {g} {r}\n"));
            }
        }
    }
    std::fs::write(&path, cube).unwrap();
    let mut d = Driver::demo();
    let files = d.scripted_files();
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.frames(4);
    d.click("effectControls.lumetri.input_lut");
    d.frames(2);
    let over = d.expect_rect("effectControls.lumetri.input_lut.lut.none");
    for _ in 0..20 {
        if d.has("effectControls.lumetri.input_lut.browse") {
            break;
        }
        d.ok("ui.scroll", json!({"x": over[0] + over[2] / 2.0, "y": over[1] + over[3] / 2.0, "dy": -120.0}));
        d.frames(2);
    }
    d.click("effectControls.lumetri.input_lut.browse");
    assert_eq!(files.requests().len(), 1, "the file picker is open");
    // while the picker is open, the first Lumetri goes and the second moves into its slot
    let index = d
        .harness
        .state()
        .session
        .active_sequence()
        .unwrap()
        .find_item(filmcraft_project::ClipId(clip))
        .unwrap()
        .1
        .effects
        .iter()
        .position(|e| e.effect == "lumetri")
        .unwrap();
    d.exec("effects.remove", json!({"clip": clip, "index": index}));
    files.answer_next(Picked::Paths(vec![path.clone()])).unwrap();
    d.frames(6);
    let e = lumetri(&mut d, clip);
    assert_eq!(e["params"]["input_lut"]["value"], json!("Text(\"\")"), "the Lumetri that moved into the slot keeps its LUT: {e}");
    assert!(d.harness.state().ui.status.contains("effects changed"), "{}", d.harness.state().ui.status);
}

/// #4915: the curve's top-right (white) point sat under the panel's floating scroll bar, so a drag
/// there scrolled the panel instead of moving the point.
#[test]
fn the_top_right_curve_point_is_not_under_the_scroll_bar() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.frames(3);
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.frames(3);
    d.click("lumetri.section.Curves");
    d.frames(2);
    let curve = |d: &mut Driver| {
        let q = d.app().session.active_sequence().unwrap().clone();
        let (_, it) = q.find_item(filmcraft_project::ClipId(clip)).unwrap();
        let e = it.effects.iter().find(|e| e.effect == "lumetri").unwrap();
        e.param("curve_luma").and_then(|p| p.value.as_curve().map(|c| c.to_vec())).unwrap_or_default()
    };
    let before = curve(&mut d);
    let r = d.element("lumetri.curve.curve_luma").expect("the luma curve is shown");
    let (x, y) = (r[0] + r[2] - 1.0, r[1] + 1.0);
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x - r[2] * 0.1, "y": y + r[3] * 0.3}, "steps": 60}));
    d.frames(3);
    let after = curve(&mut d);
    assert_ne!(after, before, "the drag moved the white point");
    assert_eq!(after.len(), before.len(), "the white point moved, no point was added: {after:?}");
    assert!(after.iter().all(|p| p[1] < 0.9), "the white point came down: {after:?}");
}

/// With no video clip selected the Color Grading panel grades the clip the Program monitor shows at the playhead, on
/// the topmost shown video track, and says so; a selected clip takes over; an empty spot shows a notice.
#[test]
fn lumetri_grades_the_clip_at_the_playhead_when_none_is_selected() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(3);
    let title = |d: &mut Driver| d.ok("ui.elements", json!({"prefix": "lumetri.clip"}))[0]["label"].as_str().unwrap_or_default().to_string();
    let shown = title(&mut d);
    assert!(shown.contains("(at playhead)"), "the playhead picked the clip: {shown}");

    // the clip under the playhead on the topmost video track that has one
    let seq = d.exec("sequence.inspect", json!({}));
    let playhead = d.harness.state().session.playhead().0;
    let under = seq["video"].as_array().unwrap().iter().rev().find_map(|track| {
        track["items"].as_array().unwrap().iter().find(|it| {
            let start = it["start"].as_i64().unwrap();
            start <= playhead && playhead < start + it["duration"].as_i64().unwrap()
        })
    });
    let under = under.expect("a clip under the playhead").clone();
    assert!(shown.contains(under["name"].as_str().unwrap()), "{shown} names {under}");
    d.click("lumetri.add");
    d.frames(2);
    assert!(!lumetri(&mut d, under["clip"].as_u64().unwrap()).is_null(), "Add put Color Grading on the clip at the playhead");

    // a selected clip is graded instead, without the playhead note
    d.exec("timeline.select", json!({"clips": [under["clip"]]}));
    d.frames(2);
    assert!(!title(&mut d).contains("(at playhead)"));

    // nothing under the playhead and nothing selected: the panel says so
    d.exec("timeline.select", json!({"clips": []}));
    d.exec("playhead.set", json!({"seconds": 3600}));
    d.frames(3);
    assert!(d.ids("lumetri.clip").is_empty(), "no clip to grade past the sequence's end");
}

/// With nothing selected the Color Grading panel passes over the clip on a locked track, and the one on a track that is
/// not targeted, and grades the clip below, as Select Clip at Playhead picks it.
#[test]
fn lumetri_at_the_playhead_passes_over_locked_and_untargeted_tracks() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.exec("timeline.select", json!({"clips": []}));
    // a spot where a clip on V2 covers one on V1
    let seq = d.exec("sequence.inspect", json!({}));
    let span = |it: &Value| (it["start"].as_i64().unwrap(), it["start"].as_i64().unwrap() + it["duration"].as_i64().unwrap());
    let (over, under, at) = seq["video"][1]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|top| {
            let (s, e) = span(top);
            seq["video"][0]["items"].as_array().unwrap().iter().find_map(|low| {
                let (ls, le) = span(low);
                let (from, to) = (s.max(ls), e.min(le));
                (from < to)
                    .then(|| (top["name"].as_str().unwrap().to_owned(), (low["name"].as_str().unwrap().to_owned(), low["clip"].clone()), (from + to) / 2))
            })
        })
        .expect("the demo stacks a clip on V2 over one on V1");
    let (under, under_id) = under;
    assert_ne!(over, under, "the two clips have names apart");
    d.harness.state_mut().session.set_playhead(filmcraft_time::Tick(at));
    d.frames(3);
    let title = |d: &mut Driver| d.ok("ui.elements", json!({"prefix": "lumetri.clip"}))[0]["label"].as_str().unwrap_or_default().to_string();
    assert!(title(&mut d).contains(&over), "the top clip is graded while V2 is open");

    d.exec("timeline.setTrack", json!({"track": "V2", "locked": true}));
    d.frames(3);
    let locked = title(&mut d);
    assert!(locked.contains(&under) && !locked.contains(&over), "a locked V2 is passed over: {locked}");
    let target = d.ok("ui.inspect", json!({}))["colorGrading"].clone();
    assert_eq!(target["atPlayhead"], true, "a script reads that the playhead chose the clip: {target}");
    assert_eq!(target["clip"], under_id, "and which clip: {target}");

    d.exec("timeline.setTrack", json!({"track": "V2", "locked": false}));
    d.exec("timeline.setTargeting", json!({"track": "V2", "targeted": false}));
    d.frames(3);
    let untargeted = title(&mut d);
    assert!(untargeted.contains(&under) && !untargeted.contains(&over), "an untargeted V2 is passed over: {untargeted}");
}

/// With nothing selected, Export .cube… run as a command exports the graded clip the panel shows at the playhead, as
/// its enabled state promises, through the save dialog and given a path.
#[test]
fn export_cube_command_exports_the_graded_clip_at_the_playhead() {
    let mut d = Driver::demo();
    let clip = select_first_clip(&mut d);
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(3);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("playhead-grade.cube");
    let files = d.scripted_files();
    let result = d.ok("ui.menu.invoke", json!({"id": "lumetri.exportCube", "params": {"size": 9}}));
    assert_eq!(result["dialog"], "open", "{result}");
    files.answer_next(Picked::Saved { path: path.clone(), file_type: None }).unwrap();
    d.frames(6);
    assert!(std::fs::read_to_string(&path).unwrap().contains("LUT_3D_SIZE 9"));
    std::fs::remove_file(&path).unwrap();

    // given a path, without the dialog, it exports the same clip
    d.ok("ui.menu.invoke", json!({"id": "lumetri.exportCube", "params": {"path": path.to_string_lossy(), "size": 9}}));
    assert!(std::fs::read_to_string(&path).unwrap().contains("LUT_3D_SIZE 9"), "the direct export wrote the file");
    std::fs::remove_file(&path).unwrap();
}

/// A slider held while the playhead crosses into the next clip stops there, even when both clips hold the same value:
/// the rest of the press does not grade the clip the panel now shows.
#[test]
fn a_lumetri_drag_held_across_a_cut_leaves_the_next_clip_alone() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    let seq = d.exec("sequence.inspect", json!({}));
    for track in 2..=seq["video"].as_array().unwrap().len() {
        d.exec("timeline.setTargeting", json!({"track": format!("V{track}"), "targeted": false}));
    }
    let items = seq["video"][0]["items"].as_array().unwrap().clone();
    let end = |it: &Value| it["start"].as_i64().unwrap() + it["duration"].as_i64().unwrap();
    let (first, next) = items
        .windows(2)
        .find(|pair| end(&pair[0]) == pair[1]["start"].as_i64().unwrap())
        .map(|pair| (pair[0].clone(), pair[1].clone()))
        .expect("the demo has two clips that meet on V1");
    let (first, next) = (first["clip"].as_u64().unwrap(), next["clip"].as_u64().unwrap());
    d.exec("effects.apply", json!({"clips": [first, next], "effect": "lumetri"}));
    d.exec("timeline.select", json!({"clips": []}));
    let middle = |it: &Value| filmcraft_time::Tick(it["start"].as_i64().unwrap() + it["duration"].as_i64().unwrap() / 2);
    let place = |clip: u64| items.iter().find(|it| it["clip"] == clip).map(middle).unwrap();
    d.harness.state_mut().session.set_playhead(place(first));
    d.frames(3);
    let before = (lumetri(&mut d, first), lumetri(&mut d, next));
    assert_eq!(before.0["params"]["exposure"], before.1["params"]["exposure"], "both clips start at the same Exposure");
    let r = d.element("lumetri.param.exposure.track").expect("the Exposure slider");
    let mut at = egui::pos2(r[0] + r[2] * 0.5, r[1] + r[3] / 2.0);
    let push = |d: &mut Driver, e: egui::Event| d.harness.input_mut().events.push(e);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    push(&mut d, egui::Event::PointerMoved(at));
    d.frames(1);
    push(&mut d, button(at, true));
    d.frames(2);
    // The playhead crosses the cut while the slider is held.
    d.harness.state_mut().session.set_playhead(place(next));
    d.frames(2);
    for _ in 0..6 {
        at.x += 8.0;
        push(&mut d, egui::Event::PointerMoved(at));
        d.frames(1);
    }
    push(&mut d, button(at, false));
    d.frames(3);
    assert_eq!(lumetri(&mut d, next), before.1, "the rest of the press leaves the next clip as it was");
    assert_eq!(lumetri(&mut d, first), before.0, "and the clip it started on");
}
