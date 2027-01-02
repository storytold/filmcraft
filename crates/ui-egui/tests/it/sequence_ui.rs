//! Headless UI tests of the Sequence / Markers menu additions: the Add Tracks and Delete Tracks dialogs, the
//! through-edit marks and duplicate frame markers on the timeline, the Markers panel colour filter and the Shift+; gap key.
//! The real `FilmcraftApp` under `egui_kittest`, driven over the control channel by automation id.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `sequence-settings-*.png` there; without it no GPU is needed.

use crate::support::{Drive, Launch, builder, demo_session, driver, snapshot_dir, with_snapshots};
use serde_json::{Value, json};

driver!(Driver);

fn marker_draft(d: &Driver) -> craft::timeline::ui::MarkerDraft {
    let id = d.harness.state().ui.marker_properties.as_ref().unwrap().dialog;
    craft::ui::shell::WindowDialogs::of(&d.harness.ctx, &craft::ui::runtime::env::WindowKey::main())
        .with(|host| host.get_by_id::<craft::timeline::ui::MarkerDialog>(id).unwrap().draft_value().clone())
}

/// The colour the open Add Custom Color dialog holds (production read its `color_editor`).
fn color_dialog_value(d: &Driver) -> filmcraft_project::HexColor {
    craft::ui::shell::WindowDialogs::of(&d.harness.ctx, &craft::ui::runtime::env::WindowKey::main())
        .with(|host| host.get::<filmcraft_ui_egui::panels::custom_colors::AddCustomColorDialog>().expect("the Add Custom Color dialog is open").value())
}

fn dialog_open(d: &Driver, key: &str) -> bool {
    craft::ui::shell::WindowDialogs::of(&d.harness.ctx, &craft::ui::runtime::env::WindowKey::main())
        .with(|host| host.open_dialogs().iter().any(|dialog| dialog.key.as_deref() == Some(key)))
}

/// The `ui.elements` row of the widget keyed `id` (its `value`, `enabled`, `rect`); it must be on screen.
fn keyed(d: &mut Driver, id: &str) -> Value {
    d.find_element(id).unwrap_or_else(|| panic!("no widget keyed {id} on screen"))
}

fn element_value(d: &mut Driver, id: &str) -> String {
    keyed(d, id)["value"].as_str().unwrap_or_else(|| panic!("{id} has no value")).to_owned()
}

fn marker_draft_text(d: &mut Driver, field: &str) -> String {
    element_value(d, &format!("markerProperties.{field}"))
}

#[test]
fn marker_navigation_saves_one_edit_skips_noops_and_orders_coincident_markers() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let last = d.exec("markers.add", json!({"frame":90}))["marker"].as_u64().unwrap();
    let first = d.exec("markers.add", json!({"frame":30}))["marker"].as_u64().unwrap();
    let second = d.exec("markers.add", json!({"frame":30}))["marker"].as_u64().unwrap();
    let before = d.app().session.project.to_json();
    let history = d.app().session.history.undo.len();
    let owner = filmcraft_ui_egui::panels::marker_properties::Owner::current(d.app(), false).unwrap();
    let marker = owner.details(d.app()).unwrap().3.into_iter().find(|m| m.id.0 == first).unwrap();
    let ctx = d.harness.ctx.clone();
    filmcraft_ui_egui::panels::marker_properties::open_owned(d.app(), &ctx, &marker, owner);
    d.frames(3);
    let previous = keyed(&mut d, "markerProperties.previous");
    assert_eq!(previous["enabled"], false);
    d.set_text("markerProperties.name", "Reviewed");
    d.set_text("markerProperties.author", "BENJI");
    d.set_text("markerProperties.comment", "Keep this note");
    d.click("markerProperties.preset.Mango");
    d.click("markerProperties.kind.chapter");
    d.snapshot("marker-editor-navigation", "markerProperties.");
    d.click("markerProperties.next");
    assert_eq!(d.app().ui.marker_properties.as_ref().unwrap().marker, second);
    let marker = d.app().session.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == first).unwrap().clone();
    assert_eq!((&*marker.name, &*marker.author, &*marker.comment), ("Reviewed", "BENJI", "Keep this note"));
    assert_eq!(marker.color, filmcraft_project::Label::Mango);
    assert_eq!(marker.kind, filmcraft_project::MarkerKind::Chapter);
    assert_eq!(d.app().session.history.undo.len(), history + 1);
    let saved = d.app().session.project.to_json();
    d.click("markerProperties.previous");
    assert_eq!(d.app().ui.marker_properties.as_ref().unwrap().marker, first);
    d.click("markerProperties.next");
    assert_eq!(d.app().ui.marker_properties.as_ref().unwrap().marker, second);
    assert_eq!(d.app().session.history.undo.len(), history + 1);
    d.set_text("markerProperties.comment", "Discard this draft");
    d.click("markerProperties.cancel");
    assert_eq!(d.app().session.project.to_json(), saved);
    d.double_click(&format!("timeline.marker.{last}"));
    let next = keyed(&mut d, "markerProperties.next");
    assert_eq!(next["enabled"], false);
    d.click("markerProperties.apply");
    assert_eq!(d.app().session.history.undo.len(), history + 1);
    d.exec("edit.undo", json!({}));
    assert_eq!(d.app().session.project.to_json(), before);
    d.exec("edit.redo", json!({}));
    assert_eq!(d.app().session.project.to_json(), saved);
}

#[test]
fn marker_navigation_rejects_invalid_drafts_without_moving_or_mutating() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let first = d.exec("markers.add", json!({"frame":30}))["marker"].as_u64().unwrap();
    let second = d.exec("markers.add", json!({"frame":90}))["marker"].as_u64().unwrap();
    d.double_click(&format!("timeline.marker.{first}"));
    let before = d.app().session.project.to_json();
    let history = d.app().session.history.undo.len();
    let time = marker_draft_text(&mut d, "time");
    for (field, invalid, reset) in [("time", "invalid".to_owned(), time), ("author", "x".repeat(1025), String::new())] {
        d.set_text(&format!("markerProperties.{field}"), &invalid);
        d.click("markerProperties.next");
        let draft = d.app().ui.marker_properties.as_ref().unwrap();
        assert_eq!(draft.marker, first);
        assert_eq!(element_value(&mut d, &format!("markerProperties.{field}")), invalid);
        assert_eq!(d.app().session.project.to_json(), before);
        assert_eq!(d.app().session.history.undo.len(), history);
        d.set_text(&format!("markerProperties.{field}"), &reset);
    }
    d.click("markerProperties.kind.webLink");
    d.set_text("markerProperties.url", "file:///tmp/test");
    d.click("markerProperties.next");
    assert_eq!(d.app().ui.marker_properties.as_ref().unwrap().marker, first);
    assert_eq!(d.app().session.project.to_json(), before);
    d.set_text("markerProperties.url", "");
    d.click("markerProperties.kind.comment");
    d.click("markerProperties.range");
    d.set_text("markerProperties.duration", "00:00:00:00");
    d.click("markerProperties.next");
    assert_eq!(d.app().ui.marker_properties.as_ref().unwrap().marker, first);
    assert_eq!(d.app().session.project.to_json(), before);
    d.click("markerProperties.range");
    assert!(!marker_draft(&d).range);
    d.click("markerProperties.next");
    let draft = d.app().ui.marker_properties.as_ref().unwrap();
    assert_eq!(draft.marker, second, "{draft:?}");
    assert_eq!(d.app().session.history.undo.len(), history);
}

#[test]
fn marker_navigation_keeps_the_original_source_owner_after_source_switch() {
    let mut d = Driver::demo();
    d.exec("sequence.settings", json!({"videoDisplay":"feet35"}));
    d.exec("source.open", json!({"item":5}));
    d.exec("markers.clearAll", json!({"target":"source"}));
    let first = d.exec("markers.add", json!({"target":"source","time":0}))["marker"].as_u64().unwrap();
    let second = d.exec("markers.add", json!({"target":"source","time":254016000000_i64}))["marker"].as_u64().unwrap();
    let owner = filmcraft_ui_egui::panels::marker_properties::Owner::Source(5);
    let (_, source_rate, _, markers) = owner.details(d.app()).unwrap();
    let marker = markers.into_iter().find(|m| m.id.0 == first).unwrap();
    let ctx = d.harness.ctx.clone();
    filmcraft_ui_egui::panels::marker_properties::open_owned(d.app(), &ctx, &marker, owner);
    d.frames(3);
    d.exec("source.open", json!({"item":6}));
    let unrelated = d.app().session.project.item(filmcraft_project::ItemId(6)).unwrap().clone();
    d.set_text("markerProperties.name", "Original source edit");
    d.set_text("markerProperties.time", "1+01");
    d.click("markerProperties.next");
    let draft = d.app().ui.marker_properties.as_ref().unwrap();
    assert_eq!(draft.owner, owner);
    assert_eq!(draft.marker, second);
    let saved = owner.details(d.app()).unwrap().3.into_iter().find(|m| m.id.0 == first).unwrap();
    assert_eq!(saved.name, "Original source edit");
    assert_eq!(saved.start, source_rate.tick_of(17));
    assert_eq!(d.app().session.project.item(filmcraft_project::ItemId(6)).unwrap(), &unrelated);
    assert_eq!(d.app().session.state.source_item, Some(filmcraft_project::ItemId(6)));
    d.click("markerProperties.cancel");
}

#[test]
fn marker_editor_start_and_duration_follow_the_sequence_display_format() {
    for (format, start, duration) in
        [("timecode", "00:00:02:04", "00:00:00:17"), ("frames", "52", "17"), ("feet35", "3+04", "1+01"), ("feet16", "1+12", "0+17")]
    {
        let mut d = Driver::demo();
        d.exec("sequence.settings", json!({"fps":24,"dropFrame":false,"videoDisplay":format}));
        d.exec("markers.clearAll", json!({}));
        let id = d.exec("markers.add", json!({"frame":30}))["marker"].as_u64().unwrap();
        let key = format!("timeline.marker.{id}");
        let rate = d.app().session.sequence_rate();
        let before = d.app().session.project.clone();
        let history = d.app().session.history.undo.len();

        d.double_click(&key);
        d.set_text("markerProperties.time", start);
        d.click("markerProperties.range");
        d.set_text("markerProperties.duration", duration);
        d.click("markerProperties.apply");
        assert!(d.app().ui.marker_properties.is_none(), "{format}: valid range saved");
        let marker = &d.app().session.active_sequence().unwrap().markers[0];
        assert_eq!((marker.id.0, marker.start, marker.duration), (id, rate.tick_of(52), rate.tick_of(17)), "{format} saves both fields");
        assert_eq!(d.app().session.history.undo.len(), history + 1);

        d.double_click(&key);
        assert_eq!(marker_draft_text(&mut d, "time"), start, "{format}: reopened start");
        assert_eq!(marker_draft_text(&mut d, "duration"), duration, "{format}: reopened duration");
        if format == "frames" {
            let saved = d.app().session.project.clone();
            d.set_text("markerProperties.duration", "0");
            d.click("markerProperties.apply");
            assert!(d.app().ui.marker_properties.is_some(), "a checked range refuses zero duration");
            assert_eq!(d.app().session.project, saved);
            assert_eq!(d.app().session.history.undo.len(), history + 1);
            d.click("markerProperties.range");
            d.click("markerProperties.apply");
            assert!(d.app().ui.marker_properties.is_none(), "turning Range off saves a point marker");
            let marker = &d.app().session.active_sequence().unwrap().markers[0];
            assert_eq!((marker.start, marker.duration), (rate.tick_of(52), filmcraft_time::Tick::ZERO));
            assert_eq!(d.app().session.history.undo.len(), history + 2);
            d.exec("edit.undo", json!({}));
            assert_eq!(d.app().session.project, saved);
        } else {
            d.click("markerProperties.cancel");
        }
        d.exec("edit.undo", json!({}));
        assert_eq!(d.app().session.project, before, "one Undo restores the original point marker");
    }
}

#[test]
fn marker_navigation_keeps_the_original_sequence_after_sequence_switch() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let first = d.exec("markers.add", json!({"frame":30}))["marker"].as_u64().unwrap();
    let second = d.exec("markers.add", json!({"frame":90}))["marker"].as_u64().unwrap();
    let owner = filmcraft_ui_egui::panels::marker_properties::Owner::current(d.app(), false).unwrap();
    d.double_click(&format!("timeline.marker.{first}"));
    d.exec("file.newSequence", json!({"name":"Unrelated sequence"}));
    let active = d.app().session.state.active_sequence;
    let unrelated = d.app().session.active_sequence().unwrap().clone();
    d.set_text("markerProperties.name", "Original sequence edit");
    d.click("markerProperties.next");
    let draft = d.app().ui.marker_properties.as_ref().unwrap();
    assert_eq!(draft.owner, owner);
    assert_eq!(draft.marker, second);
    assert_eq!(owner.details(d.app()).unwrap().3.iter().find(|m| m.id.0 == first).unwrap().name, "Original sequence edit");
    assert_eq!(d.app().session.active_sequence().unwrap(), &unrelated);
    assert_eq!(d.app().session.state.active_sequence, active);
    d.click("markerProperties.cancel");
}

#[test]
fn review_marker_double_click_over_work_area_preserves_project_and_history() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let point = d.exec("markers.add", json!({"frame":36}))["marker"].as_u64().unwrap();
    let range = d.exec("markers.addRange", json!({"frame":48,"durationFrames":24}))["marker"].as_u64().unwrap();
    let rate = d.app().session.sequence_rate();
    d.exec("sequence.setWorkArea", json!({"start":rate.tick_of(24).0,"end":rate.tick_of(120).0}));
    d.ok("ui.menu.invoke", json!({"id":"view.zoomToSequence"}));
    d.frames(60);
    let before = d.app().session.project.to_json();
    let area = d.app().session.active_sequence().unwrap().work_area;
    let history = d.app().session.history.undo.len();
    for (id, marker) in
        [(format!("timeline.marker.{point}"), point), (format!("timeline.marker.{range}"), range), (format!("timeline.markerEnd.{range}"), range)]
    {
        let elements = d.ok("ui.elements", json!({"prefix":id}));
        let rect = elements.as_array().unwrap().iter().find(|e| e["id"] == id).unwrap()["rect"].as_array().unwrap();
        let pos = egui::pos2(
            (rect[0].as_f64().unwrap() + rect[2].as_f64().unwrap() / 2.0) as f32,
            (rect[1].as_f64().unwrap() + rect[3].as_f64().unwrap() - 0.5) as f32,
        );
        let hit = d.ok("ui.timeline.hit", json!({"x":pos.x,"y":pos.y}));
        assert_eq!(hit["hit"], "workArea", "the regression must exercise the overlapping hit rectangles");
        d.double_click_at(pos);
        assert_eq!(d.app().ui.marker_properties.as_ref().unwrap().marker, marker);
        assert_eq!(d.app().session.active_sequence().unwrap().work_area, area, "opening marker properties must not change the work area");
        assert_eq!(d.app().session.history.undo.len(), history);
        d.snapshot("marker-work-area-overlap", "markerProperties.");
        d.click("markerProperties.cancel");
        assert_eq!(d.app().session.project.to_json(), before);
        assert_eq!(d.app().session.history.undo.len(), history);
    }
    let elements = d.ok("ui.elements", json!({"prefix":"timeline.workArea"}));
    let rect = elements.as_array().unwrap().iter().find(|e| e["id"] == "timeline.workArea").unwrap()["rect"].as_array().unwrap();
    let pos =
        egui::pos2((rect[0].as_f64().unwrap() + rect[2].as_f64().unwrap() / 2.0) as f32, (rect[1].as_f64().unwrap() + rect[3].as_f64().unwrap() / 2.0) as f32);
    d.double_click_at(pos);
    assert!(d.app().ui.marker_properties.is_none());
    assert_ne!(d.app().session.active_sequence().unwrap().work_area, area);
    assert_eq!(d.app().session.history.undo.len(), history + 1);
    d.exec("edit.undo", json!({}));
    assert_eq!(d.app().session.project.to_json(), before);
}

fn click_open_link(d: &mut Driver) -> Vec<craft::ui::runtime::open::OpenRequest> {
    let rect = d.element("markerProperties.openLink").unwrap();
    let pos = egui::pos2(rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(pos));
    d.frames(1);
    for pressed in [true, false] {
        d.harness.input_mut().events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        d.frames(1);
    }
    craft::ui::runtime::frame::take_output(&d.harness.ctx).opened
}

#[test]
fn web_link_editor_keeps_notes_and_opens_only_after_an_explicit_click() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let marker = d.exec("markers.add", json!({"frame":30,"name":"Review","comment":"Original notes"}))["marker"].as_u64().unwrap();
    let before = d.app().session.project.to_json();
    let history = d.app().session.history.undo.len();
    d.double_click(&format!("timeline.marker.{marker}"));
    assert!(d.ids("markerProperties.url").is_empty());
    d.click("markerProperties.kind.webLink");
    d.set_text("markerProperties.url", "https://example.com/review?take=2#notes");
    d.set_text("markerProperties.comment", "Awaiting producer approval");
    d.snapshot("web-link-marker-editor", "markerProperties.");
    assert_eq!(d.app().session.project.to_json(), before);
    assert!(craft::ui::runtime::frame::take_output(&d.harness.ctx).opened.is_empty());
    let requests = click_open_link(&mut d);
    assert_eq!(requests, vec![craft::ui::runtime::open::OpenRequest::url("https://example.com/review?take=2#notes", true)]);
    assert_eq!(d.app().session.project.to_json(), before);
    assert_eq!(d.app().session.history.undo.len(), history);
    d.click("markerProperties.kind.comment");
    assert!(d.ids("markerProperties.url").is_empty());
    d.click("markerProperties.kind.webLink");
    assert_eq!(marker_draft(&d).url, "https://example.com/review?take=2#notes");
    d.click("markerProperties.cancel");
    assert_eq!(d.app().session.project.to_json(), before);
    d.double_click(&format!("timeline.marker.{marker}"));
    d.click("markerProperties.kind.webLink");
    d.set_text("markerProperties.url", "https://example.com/final");
    d.set_text("markerProperties.comment", "Keep notes separately");
    d.click("markerProperties.apply");
    let saved = d.app().session.active_sequence().unwrap().markers[0].clone();
    assert_eq!((&*saved.url, &*saved.comment), ("https://example.com/final", "Keep notes separately"));
    assert_eq!(d.app().session.history.undo.len(), history + 1);
    d.exec("edit.undo", json!({}));
    assert_eq!(d.app().session.project.to_json(), before);
    d.exec("edit.redo", json!({}));
    d.exec("playhead.set", json!({"frame":30}));
    d.frames(3);
    assert!(craft::ui::runtime::frame::take_output(&d.harness.ctx).opened.is_empty(), "editing, reopening, Undo/Redo and seeking must never launch a browser");
    d.double_click(&format!("timeline.marker.{marker}"));
    assert_eq!(marker_draft(&d).url, saved.url);
    d.click("markerProperties.kind.comment");
    d.click("markerProperties.apply");
    assert_eq!(d.app().session.active_sequence().unwrap().markers[0].url, saved.url, "type changes must not discard the hidden URL");
}

#[test]
fn web_link_rejects_unsafe_addresses_and_preserves_draft_on_browser_failure() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let marker = d.exec("markers.add", json!({"frame":30}))["marker"].as_u64().unwrap();
    d.double_click(&format!("timeline.marker.{marker}"));
    d.click("markerProperties.kind.webLink");
    let before = d.app().session.project.to_json();
    for bad in ["file:///tmp/test", "javascript:alert(1)", "example.com", "https://"] {
        d.set_text("markerProperties.url", bad);
        assert_eq!(keyed(&mut d, "markerProperties.openLink")["enabled"], false);
        d.click("markerProperties.apply");
        assert_eq!(d.app().session.project.to_json(), before);
        assert!(d.app().ui.marker_properties.is_some());
    }
    d.set_text("markerProperties.url", "https://example.com/review");
    let requests = click_open_link(&mut d);
    assert_eq!(requests, vec![craft::ui::runtime::open::OpenRequest::url("https://example.com/review", true)]);
    assert_eq!(marker_draft(&d).url, "https://example.com/review");
    assert_eq!(d.app().session.project.to_json(), before);
}

#[test]
fn closing_project_discards_palette_and_clip_color_drafts_and_native_sessions() {
    let mut d = Driver::demo();
    let probe = NativeProbe::install(&mut d);
    d.ok("ui.panel.show", json!({"panel":"Markers"}));
    d.frames(3);
    d.click("markers.manageColors");
    d.click("palette.add");
    d.frames(3); // the editor opens the system panel itself, as production's did
    assert_eq!(probe.opens.get(), 1);
    d.exec("file.closeProject", json!({"force":true}));
    d.frames(3);
    assert!(!dialog_open(&d, "palette"));
    assert_eq!(probe.drops.get(), 1);
    assert!(d.app().session.project.custom_colors.is_empty());
    d.exec("file.openDemoProject", json!({}));
    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("timeline.select", json!({"clips":[clip.0]}));
    d.ok("ui.click", json!({"id":format!("timeline.clip.{}",clip.0),"button":"right"}));
    d.frames(3);
    d.click("timeline.clipMenu.edit.label");
    d.click("timeline.clipMenu.label.addColor");
    d.frames(3); // the editor opens the system panel itself, as production's did
    assert_eq!(probe.opens.get(), 2);
    d.exec("file.closeProject", json!({"force":true}));
    d.frames(3);
    assert!(!dialog_open(&d, "labelColor"));
    assert_eq!(probe.drops.get(), 2);
    assert!(d.app().session.project.custom_colors.is_empty());
}

#[test]
fn custom_marker_color_adds_the_shown_color_without_an_edit() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let id = d.exec("markers.add", json!({"frame":30,"name":"Review","color":"Blue"}))["marker"].as_u64().unwrap();
    d.right_marker(id, false);
    d.click("timeline.markerMenu.label");
    d.click("timeline.markerMenu.customColor");
    assert!(!d.ids("markerColor.hex").is_empty(), "the picker opened");
    let shown = color_dialog_value(&d);
    let marker = |d: &mut Driver| d.app().session.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == id).cloned().unwrap();
    let before = marker(&mut d);
    d.click("markerColor.add");
    assert_eq!(d.app().session.project.custom_colors, vec![shown], "Add color adds the colour the picker opened with");
    assert_eq!(marker(&mut d), before, "and does not edit the marker");
}

#[test]
fn custom_marker_properties_preserve_presets_and_commit_once() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let id = d.exec("markers.add", json!({"frame":30,"name":"Review","color":"Blue"}))["marker"].as_u64().unwrap();
    let before = d.app().session.project.to_json();
    let history = d.app().session.history.undo.len();
    d.right_marker(id, false);
    d.click("timeline.markerMenu.label");
    assert_eq!(d.ids("timeline.markerMenu.color.").len(), filmcraft_project::Label::ALL.len());
    d.click("timeline.markerMenu.customColor");
    assert!(!d.ids("markerColor.hex").is_empty());
    d.click("markerColor.hex");
    d.ok("ui.key", json!({"key":"Cmd+A"}));
    // Half-typed digits are no colour: the editor says what the field wants under it, as production's did.
    assert!(d.ids("markerColor.hexNote").is_empty(), "no note while the field holds a colour");
    d.ok("ui.type", json!({"text":"#FF8"}));
    d.frames(2);
    assert!(!d.ids("markerColor.hexNote").is_empty(), "the note shows under half-typed digits");
    d.ok("ui.key", json!({"key":"Cmd+A"}));
    d.ok("ui.type", json!({"text":"#FF80C0"}));
    d.frames(2);
    assert!(d.ids("markerColor.hexNote").is_empty(), "the note goes once the digits are a colour");
    assert_eq!(d.app().session.project.to_json(), before, "color preview is only a draft");
    d.snapshot("marker-color-picker", "markerColor.");
    d.click("markerColor.add");
    assert_eq!(d.app().session.project.custom_colors, vec![filmcraft_project::HexColor([255, 128, 192])]);
    assert!(d.ids("markerColor.hex").is_empty(), "the picker is not embedded in the marker window");
    assert_eq!(d.ids("markerProperties.preset.").len(), filmcraft_project::Label::ALL.len());
    let with_palette = d.app().session.project.to_json();
    d.click("markerProperties.author");
    d.ok("ui.type", json!({"text":"BENJI"}));
    d.frames(2);
    assert_eq!(d.app().session.project.to_json(), with_palette, "typing changes only the marker draft");
    d.snapshot("marker-custom-properties", "markerProperties.");
    d.click("markerProperties.apply");
    let marker = &d.app().session.active_sequence().unwrap().markers[0];
    assert_eq!(marker.author, "BENJI");
    assert_eq!(marker.rgb(), [255, 128, 192]);
    assert_eq!(d.app().session.history.undo.len(), history + 2, "one palette addition, one marker edit");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.app().session.project.to_json(), with_palette);
    d.exec("edit.undo", json!({}));
    assert_eq!(d.app().session.project.to_json(), before);
    d.exec("edit.redo", json!({}));
    d.exec("edit.redo", json!({}));
    let second = d.exec("markers.add", json!({"frame":90,"name":"Another"}))["marker"].as_u64().unwrap();
    d.right_marker(second, false);
    d.click("timeline.markerMenu.label");
    assert_eq!(d.ids("timeline.markerMenu.color.").len(), filmcraft_project::Label::ALL.len());
    assert!(!d.ids("timeline.markerMenu.custom.#FF80C0").is_empty());
    d.snapshot("marker-custom-menu", "timeline.markerMenu.");
    d.click("timeline.markerMenu.custom.#FF80C0");
    assert_eq!(d.app().session.active_sequence().unwrap().markers[1].rgb(), [255, 128, 192]);
    d.right_marker(id, false);
    d.click("timeline.markerMenu.label");
    d.click("timeline.markerMenu.color.Blue");
    assert_eq!(d.app().session.active_sequence().unwrap().markers[0].custom_color, None);
    assert_eq!(d.app().session.active_sequence().unwrap().markers[0].author, "BENJI");
}

#[test]
fn custom_marker_cancel_and_desaturation_do_not_edit_the_project() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let id = d.exec("markers.add", json!({"frame":30,"color":"#FF0000"}))["marker"].as_u64().unwrap();
    let before = d.app().session.project.to_json();
    d.right_marker(id, false);
    d.click("timeline.markerMenu.properties");
    d.click("markerProperties.addColor");
    // Editing the colour changes only the colour dialog until Add: not the marker draft, not the project.
    let original = marker_draft(&d).custom;
    d.set_text("markerColor.hex", "FF8080");
    d.frames(2);
    assert_eq!(color_dialog_value(&d), filmcraft_project::HexColor([255, 128, 128]));
    assert_eq!(marker_draft(&d).custom, original);
    assert_eq!(d.app().session.project.to_json(), before);
    d.click("markerColor.cancel");
    d.click("markerProperties.cancel");
    assert_eq!(d.app().session.project.to_json(), before);
}

#[test]
fn custom_clip_picker_reuses_the_project_palette_and_is_undoable() {
    let mut d = Driver::demo();
    let probe = NativeProbe::install(&mut d);
    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("timeline.select", json!({"clips":[clip.0]}));
    let before = d.app().session.project.to_json();
    d.ok("ui.click", json!({"id":format!("timeline.clip.{}",clip.0),"button":"right"}));
    d.frames(3);
    d.click("timeline.clipMenu.edit.label");
    d.click("timeline.clipMenu.label.addColor");
    // The editor opens the system panel with itself, as production's did; typing hex still edits its colour.
    assert_eq!(probe.opens.get(), 1);
    d.click("labelColor.hex");
    d.ok("ui.key", json!({"key":"Cmd+A"}));
    d.ok("ui.type", json!({"text":"#12ABCD"}));
    d.frames(2);
    assert_eq!(d.app().session.project.to_json(), before);
    d.snapshot("clip-color-picker", "labelColor.");
    d.click("labelColor.apply");
    let expected = filmcraft_project::HexColor::parse("#12ABCD");
    assert_eq!(d.app().session.active_sequence().unwrap().find_item(clip).unwrap().1.custom_label_color, expected);
    assert_eq!(d.app().session.project.custom_colors, vec![expected.unwrap()]);
    d.exec("edit.undo", json!({}));
    assert_eq!(d.app().session.project.to_json(), before);
    d.exec("edit.redo", json!({}));
    let marker = d.exec("markers.add", json!({"frame":30}))["marker"].as_u64().unwrap();
    d.right_marker(marker, false);
    d.click("timeline.markerMenu.properties");
    d.click("markerProperties.custom.#12ABCD");
    d.click("markerProperties.apply");
    assert_eq!(d.app().session.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == marker).unwrap().custom_color, expected);
}

#[test]
fn marker_editor_does_not_overwrite_newer_marker_edits() {
    let mut d = Driver::demo();
    let probe = NativeProbe::install(&mut d);
    d.exec("markers.clearAll", json!({}));
    let marker = d.exec("markers.add", json!({"frame":30,"name":"Original"}))["marker"].as_u64().unwrap();
    let other = d.exec("markers.add", json!({"frame":90}))["marker"].as_u64().unwrap();
    d.right_marker(marker, false);
    d.click("timeline.markerMenu.properties");
    d.set_text("markerProperties.name", "Unsaved draft");
    d.exec("markers.edit", json!({"marker":other,"name":"Unrelated edit"}));
    d.frames(2);
    assert!(d.app().ui.marker_properties.is_some(), "unrelated marker edits must not discard the draft");
    d.click("markerProperties.addColor");
    d.frames(3); // the editor opens the system panel itself, as production's did
    assert_eq!(probe.opens.get(), 1);
    d.exec("markers.edit", json!({"marker":marker,"name":"Newer edit","comment":"Keep this"}));
    let updated = d.app().session.project.to_json();
    let history = d.app().session.history.undo.len();
    d.frames(3);
    assert!(d.app().ui.marker_properties.is_none(), "a changed marker must invalidate its old draft");
    assert_eq!(probe.drops.get(), 1, "invalidating the draft also releases its native color session");
    assert_eq!(d.app().session.project.to_json(), updated);
    assert_eq!(d.app().session.history.undo.len(), history);
    d.right_marker(marker, false);
    d.click("timeline.markerMenu.properties");
    assert_eq!(marker_draft(&d).name, "Newer edit");
    d.exec("markers.delete", json!({"marker":marker}));
    d.frames(2);
    assert!(d.app().ui.marker_properties.is_none(), "deleted markers must invalidate their drafts too");
}

#[test]
fn custom_color_dialogs_do_not_follow_a_different_project_or_saved_ui_state() {
    let mut d = Driver::demo();
    let marker = d.exec("markers.add", json!({"frame":30}))["marker"].as_u64().unwrap();
    d.right_marker(marker, false);
    d.click("timeline.markerMenu.properties");
    d.click("markerProperties.addColor");
    d.exec("file.openDemoProject", json!({"force": true}));
    d.frames(2);
    assert!(d.app().ui.marker_properties.is_none());
    assert!(!dialog_open(&d, "markerColor"));
    assert!(d.app().session.project.custom_colors.is_empty());

    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.ok("ui.click", json!({"id":format!("timeline.clip.{}",clip.0),"button":"right"}));
    d.frames(3);
    d.click("timeline.clipMenu.edit.label");
    d.click("timeline.clipMenu.label.addColor");
    let saved_ui = serde_json::to_value(&d.app().ui).unwrap();
    assert!(saved_ui.get("custom_label_color").is_none());
    assert!(saved_ui.get("marker_properties").is_none());
    d.exec("file.openDemoProject", json!({"force": true}));
    d.frames(2);
    assert!(!dialog_open(&d, "labelColor"));
    assert!(d.app().session.project.custom_colors.is_empty());
}

#[test]
fn marker_editor_time_range_delete_and_source_owner() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let id = d.exec("markers.add", json!({"frame":30,"name":"Review"}))["marker"].as_u64().unwrap();
    d.double_click(&format!("timeline.marker.{id}"));
    d.frames(3);
    assert!(d.app().ui.marker_properties.is_some());
    d.set_text("markerProperties.time", "00:00:02:00");
    d.click("markerProperties.range");
    d.set_text("markerProperties.duration", "00:00:01:00");
    d.snapshot("marker-complete-editor", "markerProperties.");
    d.click("markerProperties.apply");
    let rate = d.app().session.sequence_rate();
    let m = &d.app().session.active_sequence().unwrap().markers[0];
    assert_eq!(m.start, rate.tick_of(rate.timecode_base() * 2));
    assert_eq!(m.duration, rate.tick_of(rate.timecode_base()));
    d.right_marker(id, false);
    d.click("timeline.markerMenu.properties");
    d.click("markerProperties.range");
    assert_eq!(marker_draft_text(&mut d, "duration"), "00:00:01:00", "unchecking keeps the draft value");
    assert_eq!(keyed(&mut d, "markerProperties.duration")["enabled"], false);
    d.click("markerProperties.range");
    assert_eq!(marker_draft_text(&mut d, "duration"), "00:00:01:00", "rechecking restores the draft value");
    d.click("markerProperties.range");
    d.click("markerProperties.apply");
    assert_eq!(d.app().session.active_sequence().unwrap().markers[0].duration, filmcraft_time::Tick::ZERO);
    let second = d.exec("markers.add", json!({"frame":60}))["marker"].as_u64().unwrap();
    d.right_marker(second, false);
    d.click("timeline.markerMenu.properties");
    d.click("markerProperties.delete");
    assert_eq!(d.app().session.active_sequence().unwrap().markers.len(), 1);
    d.exec("source.open", json!({"item":5}));
    let source = d.exec("markers.add", json!({"target":"source","time":0,"name":"Source cue"}))["marker"].as_u64().unwrap();
    d.frames(3);
    d.ok("ui.click", json!({"id":format!("source.marker.{source}"),"button":"right"}));
    d.frames(3);
    d.click("monitor.markerMenu.properties");
    assert_eq!(d.app().ui.marker_properties.as_ref().unwrap().owner, filmcraft_ui_egui::panels::marker_properties::Owner::Source(5));
    d.exec("source.open", json!({"item":6}));
    d.set_text("markerProperties.author", "BENJI");
    d.click("markerProperties.apply");
    let view = filmcraft_engine::clip_ops::source_view(&d.app().session, filmcraft_project::ItemId(5)).unwrap();
    assert_eq!(view.markers[0].author, "BENJI");
}

/// Arrow keys move through Markers without seeking. A requested click in the same pass still seeks.
#[test]
fn a_requested_marker_click_seeks_beside_an_arrow_key() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let a = d.exec("markers.add", json!({"frame": 10, "name": "First"}))["marker"].as_u64().unwrap();
    let b = d.exec("markers.add", json!({"frame": 20, "name": "Second"}))["marker"].as_u64().unwrap();
    d.ok("ui.panel.show", json!({"panel": "Markers"}));
    d.frames(3);
    d.click(&format!("markers.row.{a}"));
    let before = d.app().session.playhead();
    let target = d.app().session.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == b).unwrap().start;
    assert_ne!(before, target);

    let arrow = |key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
    d.harness.input_mut().events.push(arrow(egui::Key::ArrowDown));
    d.frames(1);
    assert_eq!(d.app().session.playhead(), before, "arrow navigation leaves the playhead in place");

    let click = d.requested_click(&format!("markers.row.{b}"));
    d.harness.input_mut().events.extend([arrow(egui::Key::ArrowUp), click]);
    d.frames(1);
    assert_eq!(d.app().session.playhead(), target, "the requested row sets the playhead");
}

#[test]
fn marker_panel_search_selection_filters_and_palette_manager() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let a = d.exec("markers.add", json!({"frame":10,"name":"Review","author":"BENJI","color":"#123456"}))["marker"].as_u64().unwrap();
    let b = d.exec("markers.add", json!({"frame":20,"name":"Other","comment":"Review"}))["marker"].as_u64().unwrap();
    d.ok("ui.panel.show", json!({"panel":"Markers"}));
    d.frames(3);
    d.set_text("markers.search", "benji");
    assert_eq!(d.ids("markers.row."), vec![format!("markers.row.{a}")]);
    d.set_text("markers.search", "review");
    assert_eq!(d.ids("markers.row.").len(), 2);
    d.click(&format!("markers.row.{a}"));
    // A held modifier goes with a point: click the row's centre.
    let row = d.expect_rect(&format!("markers.row.{b}"));
    d.ok("ui.click", json!({"x":row[0]+row[2]/2.0,"y":row[1]+row[3]/2.0,"modifiers":{"command":true}}));
    d.frames(2);
    assert_eq!(d.app().ui.markers_panel.selection.items.len(), 2);
    d.frames(30);
    d.click(&format!("markers.row.{a}"));
    let row = d.expect_rect(&format!("markers.row.{b}"));
    d.ok("ui.click", json!({"x":row[0]+row[2]/2.0,"y":row[1]+row[3]/2.0,"modifiers":{"shift":true}}));
    d.frames(2);
    assert_eq!(d.app().ui.markers_panel.selection.items.len(), 2);
    d.double_click(&format!("markers.row.{a}"));
    assert!(dialog_open(&d, "markerProperties"));
    d.click("markerProperties.cancel");

    d.click("markers.selectAll");
    let history = d.app().session.history.undo.len();
    d.click("markers.bulkColor");
    d.click("markers.bulkColor.Blue");
    assert_eq!(d.app().session.history.undo.len(), history + 1);
    assert!(d.app().session.active_sequence().unwrap().markers.iter().all(|m| m.color == filmcraft_project::Label::Blue && m.custom_color.is_none()));
    d.exec("edit.undo", json!({}));
    d.frames(2);
    d.click("markers.filter.#123456");
    assert_eq!(d.ids("markers.row."), vec![format!("markers.row.{b}")]);
    d.ok("ui.menu.invoke", json!({"id":"markers.showAllMarkerColors"}));
    d.frames(3);
    assert_eq!(d.ids("markers.row.").len(), 2);
    d.click("markers.selectAll");
    d.snapshot("marker-panel", "markers.");
    d.click("markers.deleteSelected");
    assert!(d.app().session.active_sequence().unwrap().markers.is_empty());
    d.exec("edit.undo", json!({}));
    assert_eq!(d.app().session.active_sequence().unwrap().markers.len(), 2);
    d.click("markers.manageColors");
    d.click("palette.add");
    d.set_text("palette.name", "Review");
    d.set_text("paletteColor.hex", "12ABCD");
    d.snapshot("palette-color-editor", "palette");
    d.click("palette.save");
    let color = filmcraft_project::HexColor::parse("12ABCD").unwrap();
    assert_eq!(d.app().session.project.custom_color_names[&color], "Review");
    d.snapshot("project-palette-manager", "palette.");
    d.click("palette.edit.#12ABCD");
    d.set_text("palette.name", "Approved");
    // Digits that are no colour hold Save: the editor stays open and nothing is renamed until they parse.
    d.set_text("paletteColor.hex", "12345");
    d.click("palette.save");
    assert!(!d.ids("palette.name").is_empty(), "Save waits while the hex digits are no colour");
    assert!(d.app().session.project.custom_color_names.values().all(|name| name != "Approved"));
    d.set_text("paletteColor.hex", "123456");
    d.click("palette.save");
    assert_eq!(d.app().session.project.custom_color_names[&filmcraft_project::HexColor::parse("123456").unwrap()], "Approved");
    // a new name alone is saved: Save is on without a colour change
    d.click("palette.edit.#123456");
    d.set_text("palette.name", "Final");
    d.click("palette.save");
    assert_eq!(d.app().session.project.custom_color_names[&filmcraft_project::HexColor::parse("123456").unwrap()], "Final");
    d.click("palette.remove.#123456");
    assert!(d.app().session.project.custom_colors.is_empty());
    d.click("palette.close");
    d.exec("source.open", json!({"item":5}));
    let source = d.exec("markers.add", json!({"target":"source","time":0,"name":"Review source"}))["marker"].as_u64().unwrap();
    d.click("markers.scope.Source");
    assert_eq!(d.ids("markers.row."), vec![format!("markers.row.{source}")]);
    d.double_click(&format!("markers.row.{source}"));
    d.frames(3);
    assert!(d.app().ui.marker_properties.is_some());
}

#[derive(Debug)]
struct NativeProbeSession {
    state: std::rc::Rc<std::cell::Cell<craft::window::color_panel::SystemPanelState>>,
    drops: std::rc::Rc<std::cell::Cell<usize>>,
}
impl craft::color_ui::PanelSession for NativeProbeSession {
    fn poll(&self) -> Result<craft::window::color_panel::SystemPanelState, String> {
        Ok(self.state.get())
    }
    fn set(&self, color: [u8; 3]) -> Result<(), String> {
        self.state.set(craft::window::color_panel::SystemPanelState { color: Some(color), open: true });
        Ok(())
    }
}
impl Drop for NativeProbeSession {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}
struct NativeProbe {
    state: std::rc::Rc<std::cell::Cell<craft::window::color_panel::SystemPanelState>>,
    drops: std::rc::Rc<std::cell::Cell<usize>>,
    opens: std::rc::Rc<std::cell::Cell<usize>>,
}
impl NativeProbe {
    fn install(d: &mut Driver) -> Self {
        use craft::window::color_panel::SystemPanelState;
        use std::{
            cell::{Cell, RefCell},
            rc::Rc,
        };
        let probe =
            Self { state: Rc::new(Cell::new(SystemPanelState { color: None, open: false })), drops: Rc::new(Cell::new(0)), opens: Rc::new(Cell::new(0)) };
        let (state, drops, opens) = (probe.state.clone(), probe.drops.clone(), probe.opens.clone());
        d.harness.state_mut().color_panel = filmcraft_ui_egui::widgets::color_picker::ColorPanelSource::Scripted(Rc::new(RefCell::new(move |color| {
            opens.set(opens.get() + 1);
            state.set(SystemPanelState { color: Some(color), open: true });
            Ok(Box::new(NativeProbeSession { state: state.clone(), drops: drops.clone() }) as Box<dyn craft::color_ui::PanelSession>)
        })));
        probe
    }
    fn choose(&self, color: [u8; 3]) {
        self.state.set(craft::window::color_panel::SystemPanelState { color: Some(color), open: true });
    }
}

#[test]
fn adding_a_marker_keeps_creation_immediate_without_opening_editors() {
    let mut d = Driver::demo();
    let probe = NativeProbe::install(&mut d);
    d.exec("markers.clearAll", json!({}));
    d.ok("ui.set", json!({"focused":"Timeline"}));
    let _ = craft::ui::runtime::frame::take_output(&d.harness.ctx);
    d.ok("ui.key", json!({"key":"M"}));
    d.frames(3);
    assert_eq!(d.app().session.active_sequence().unwrap().markers.len(), 1);
    assert!(d.app().ui.marker_properties.is_none());
    assert!(!dialog_open(&d, "labelColor"));
    assert!(!dialog_open(&d, "markerColor"), "creation must not open the marker colour editor");
    assert_eq!(probe.opens.get(), 0, "creation must not open the native picker");
    assert!(craft::ui::runtime::frame::take_output(&d.harness.ctx).opened.is_empty(), "creation must not request an external opener");
    let marker = d.app().session.active_sequence().unwrap().markers[0].id.0;
    d.right_marker(marker, false);
    d.click("timeline.markerMenu.properties");
    assert!(d.app().ui.marker_properties.is_some());
    assert_eq!(probe.opens.get(), 0, "editing presets does not open custom color selection");
    d.click("markerProperties.addColor");
    d.frames(3); // the editor opens the system panel itself, as production's did
    assert_eq!(probe.opens.get(), 1);
}

#[test]
fn shared_picker_preserves_exact_hex_and_incomplete_input_until_confirmation() {
    let mut d = Driver::demo();
    let marker = d.exec("markers.add", json!({"frame":30,"color":"#010203"}))["marker"].as_u64().unwrap();
    let before = d.app().session.project.to_json();
    d.right_marker(marker, false);
    d.click("timeline.markerMenu.properties");
    let original_color = marker_draft(&d).custom;
    d.click("markerProperties.addColor");
    d.frames(12);
    assert_eq!(element_value(&mut d, "markerColor.hex"), "#010203", "FilmCraft writes the # in the field (HexPrefix::Hash)");
    d.set_text("markerColor.hex", "01");
    d.frames(12);
    assert_eq!(element_value(&mut d, "markerColor.hex"), "01");
    assert_eq!(marker_draft(&d).custom, original_color);
    assert_eq!(d.app().session.project.to_json(), before);
    d.set_text("markerColor.hex", "12ABCD");
    d.frames(12);
    assert_eq!(color_dialog_value(&d), filmcraft_project::HexColor([18, 171, 205]));
    assert_eq!(marker_draft(&d).custom, original_color, "the marker takes the colour only on Add");
    d.click("markerColor.cancel");
    d.click("markerProperties.cancel");
    assert_eq!(d.app().session.project.to_json(), before);
}

#[test]
fn native_marker_color_preview_cancel_and_undo_preserve_project_ownership() {
    let mut d = Driver::demo();
    let probe = NativeProbe::install(&mut d);
    d.exec("markers.clearAll", json!({}));
    let marker = d.exec("markers.add", json!({"frame":30,"color":"Blue"}))["marker"].as_u64().unwrap();
    let before = d.app().session.project.to_json();
    let history = d.app().session.history.undo.len();
    d.right_marker(marker, false);
    d.click("timeline.markerMenu.properties");
    d.click("markerProperties.addColor");
    d.frames(3); // the editor opens the system panel itself, as production's did
    assert_eq!(probe.opens.get(), 1);
    assert!(!d.ids("markerColor.hex").is_empty());
    assert!(!d.ids("markerColor.native").is_empty());
    probe.choose([18, 171, 205]);
    d.frames(3);
    assert_eq!(element_value(&mut d, "markerColor.hex"), "#12ABCD");
    assert_eq!(d.app().session.project.to_json(), before, "native color changes are draft-only");
    d.set_text("markerColor.hex", "123456");
    assert_eq!(probe.state.get().color, Some([18, 52, 86]), "typed hex updates the open system picker");
    d.set_text("markerColor.hex", "12");
    d.frames(3);
    assert_eq!(element_value(&mut d, "markerColor.hex"), "12", "polling must not erase incomplete hex input");
    d.click("markerColor.native");
    assert_eq!(probe.opens.get(), 2);
    assert_eq!(probe.drops.get(), 1);
    assert_eq!(probe.state.get().color, Some([18, 52, 86]), "reopening with incomplete hex must retain the last valid color");
    d.frames(3);
    assert_eq!(element_value(&mut d, "markerColor.hex"), "12");
    d.click("markerColor.cancel");
    assert_eq!(probe.drops.get(), 2);
    d.click("markerProperties.cancel");
    assert_eq!(d.app().session.project.to_json(), before);
    assert_eq!(d.app().session.history.undo.len(), history);
    d.right_marker(marker, false);
    d.click("timeline.markerMenu.properties");
    d.click("markerProperties.addColor");
    d.frames(3); // the editor opens the system panel itself, as production's did
    probe.choose([18, 171, 205]);
    d.frames(3);
    d.click("markerColor.add");
    assert_eq!(probe.drops.get(), 3);
    d.click("markerProperties.apply");
    assert_eq!(d.app().session.active_sequence().unwrap().markers[0].custom_color, Some(filmcraft_project::HexColor([18, 171, 205])));
    assert_eq!(d.app().session.history.undo.len(), history + 2, "one palette add and one marker apply");
    d.exec("edit.undo", json!({}));
    d.exec("edit.undo", json!({}));
    assert_eq!(d.app().session.project.to_json(), before);
    d.right_marker(marker, false);
    d.click("timeline.markerMenu.properties");
    d.click("markerProperties.addColor");
    d.frames(3); // the editor opens the system panel itself, as production's did
    d.exec("file.openDemoProject", json!({"force": true}));
    d.frames(3);
    assert_eq!(probe.drops.get(), 4, "switching projects releases the native picker");
    assert!(d.app().ui.marker_properties.is_none());
}

#[test]
fn a_system_panel_that_fails_to_open_with_the_editor_leaves_the_inline_picker_and_says_why() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"colorPanel":"fail"}));
    d.ok("ui.panel.show", json!({"panel":"Markers"}));
    d.frames(3);
    d.click("markers.manageColors");
    d.click("palette.add");
    d.frames(3);
    assert!(!d.ids("palette.panelError").is_empty(), "opening the editor asks for the panel, which fails, and the editor says so");
    assert!(d.ids("paletteColor.native").is_empty(), "the editor falls back to its inline picker, without Choose Color");
    assert!(!d.ids("paletteColor.hex").is_empty());
}

#[test]
fn native_clip_and_palette_colors_keep_confirmation_and_close_the_panel() {
    let mut d = Driver::demo();
    let probe = NativeProbe::install(&mut d);
    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("timeline.select", json!({"clips":[clip.0]}));
    let before = d.app().session.project.to_json();
    d.ok("ui.click", json!({"id":format!("timeline.clip.{}",clip.0),"button":"right"}));
    d.frames(3);
    d.click("timeline.clipMenu.edit.label");
    d.click("timeline.clipMenu.label.addColor");
    d.frames(3); // the editor opens the system panel itself, as production's did
    probe.choose([18, 171, 205]);
    d.frames(3);
    assert_eq!(d.app().session.project.to_json(), before);
    d.click("labelColor.apply");
    assert_eq!(probe.drops.get(), 1);
    assert_eq!(d.app().session.active_sequence().unwrap().find_item(clip).unwrap().1.custom_label_color, Some(filmcraft_project::HexColor([18, 171, 205])));
    d.exec("edit.undo", json!({}));
    assert_eq!(d.app().session.project.to_json(), before);
    d.ok("ui.panel.show", json!({"panel":"Markers"}));
    d.frames(3);
    d.click("markers.manageColors");
    d.click("palette.add");
    d.frames(3); // the editor opens the system panel itself, as production's did
    probe.choose([17, 34, 51]);
    d.frames(3);
    d.click("palette.cancelEdit");
    assert_eq!(probe.drops.get(), 2);
    assert_eq!(d.app().session.project.to_json(), before);
    d.click("palette.add");
    d.frames(3); // the editor opens the system panel itself, as production's did
    probe.choose([17, 34, 51]);
    d.frames(3);
    d.set_text("palette.name", "Review");
    d.click("palette.save");
    assert_eq!(probe.drops.get(), 3);
    assert_eq!(d.app().session.project.custom_color_names[&filmcraft_project::HexColor([17, 34, 51])], "Review");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.app().session.project.to_json(), before);
}

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder().with_step_dt(1.0 / 60.0)))
    }
    fn double_click(&mut self, id: &str) {
        self.frames(3);
        let v = self.ok("ui.elements", json!({"prefix":id}));
        let rect = v.as_array().unwrap().iter().find(|e| e["id"] == id).unwrap()["rect"].as_array().unwrap();
        let pos = egui::pos2(
            (rect[0].as_f64().unwrap() + rect[2].as_f64().unwrap() / 2.0) as f32,
            (rect[1].as_f64().unwrap() + rect[3].as_f64().unwrap() / 2.0) as f32,
        );
        self.double_click_at(pos);
    }

    fn double_click_at(&mut self, pos: egui::Pos2) {
        // Control-channel event pacing is too slow for a physical double click.
        self.frames(60);
        self.harness.input_mut().events.push(egui::Event::PointerMoved(pos));
        self.frames(1);
        for _ in 0..2 {
            for pressed in [true, false] {
                self.harness.input_mut().events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                });
                self.frames(1);
            }
        }
        self.frames(3);
    }

    fn set_text(&mut self, id: &str, text: &str) {
        self.click(id);
        self.ok("ui.key", json!({"key":"Cmd+A"}));
        if text.is_empty() {
            self.ok("ui.key", json!({"key":"Backspace"}));
        } else {
            self.ok("ui.type", json!({"text":text}));
        }
        self.frames(2);
    }

    /// (video, audio, submix) track names of the active sequence, lowest first.
    fn tracks(&mut self) -> [Vec<String>; 3] {
        let q = self.app().session.active_sequence().unwrap();
        [&q.video_tracks, &q.audio_tracks, &q.submix_tracks].map(|t| t.iter().map(|t| t.name.clone()).collect())
    }

    fn value(&mut self, id: &str) -> String {
        element_value(self, id)
    }

    /// With `FILMCRAFT_UI_SNAPSHOT_DIR` set, render the window offscreen and write `<name>.png`,
    /// cropped to the elements whose ids start with `prefix`.
    fn snapshot(&mut self, name: &str, prefix: &str) {
        let Some(dir) = snapshot_dir() else { return };
        let v = self.ok("ui.elements", json!({"prefix": prefix}));
        let mut bb = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for e in v.as_array().unwrap() {
            let r: Vec<f32> = e["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap() as f32).collect();
            bb = [bb[0].min(r[0]), bb[1].min(r[1]), bb[2].max(r[0] + r[2]), bb[3].max(r[1] + r[3])];
        }
        self.frames(2);
        let img = match self.harness.render() {
            Ok(i) => i,
            Err(e) => {
                eprintln!("snapshot {name} skipped: {e}");
                return;
            }
        };
        let ppp = img.width() as f32 / self.harness.ctx.content_rect().width();
        let x0 = ((bb[0] - 24.0) * ppp).max(0.0) as u32;
        let y0 = ((bb[1] - if prefix == "markerProperties." { 75.0 } else { 40.0 }) * ppp).max(0.0) as u32;
        let x1 = (((bb[2] + 24.0) * ppp) as u32).min(img.width());
        let y1 = (((bb[3] + 24.0) * ppp) as u32).min(img.height());
        let img = image::imageops::crop_imm(&img, x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)).to_image();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.json")), serde_json::to_vec_pretty(&v).unwrap()).unwrap();
        img.save(dir.join(format!("{name}.png"))).unwrap();
    }

    fn right_marker(&mut self, marker: u64, range: bool) {
        self.frames(3);
        let id = format!("timeline.marker.{marker}");
        let elements = self.ok("ui.elements", json!({"prefix":id}));
        let rect = elements.as_array().unwrap().iter().find(|e| e["id"] == id).unwrap()["rect"].as_array().unwrap();
        let mut x = rect[0].as_f64().unwrap() + rect[2].as_f64().unwrap() / 2.0;
        let y = rect[1].as_f64().unwrap() + rect[3].as_f64().unwrap() / 2.0;
        if range {
            let app = self.app();
            let m = app.session.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == marker).unwrap();
            x += m.duration.seconds() * app.ui.timeline.time.points_per_second * 0.5;
        }
        self.ok("ui.click", json!({"x":x,"y":y,"button":"right"}));
        self.frames(3);
    }
}

#[test]
fn add_tracks_dialog_places_and_types_the_new_tracks() {
    let mut d = Driver::demo();
    let on_v2 = d.app().session.active_sequence().unwrap().video_tracks[1].items[0].id;
    d.ok("ui.menu.invoke", json!({"id": "sequence.addTracks"}));
    d.frames(3);
    d.click("addTracks.submix.type");
    let entries = d.ids("addTracks.submix.type.");
    assert!(entries.iter().any(|id| id == "addTracks.submix.type.stereo"), "{entries:?}");
    assert!(!entries.iter().any(|id| id == "addTracks.submix.type.standard"), "{entries:?}");
    d.ok("ui.key", json!({"key":"Escape"}));
    d.frames(2);
    for (field, value) in [
        ("video.placement", json!("1")),
        ("audio.placement", json!("0")),
        ("audio.type", json!("mono")),
        ("submix.type", json!("5.1")),
        ("video.amount", json!(2)),
        ("submix.amount", json!(1)),
    ] {
        d.ok("ui.dialog.set", json!({"dialog":"top", "field":field, "value":value}));
    }
    d.ok("ui.dialog.confirm", json!({"dialog":"top"}));
    // The pass that takes the answer still draws the dialog; ui.elements reads that pass's tree.
    d.frames(3);
    assert!(d.ids("addTracks.").is_empty(), "dialog closed");
    let [v, a, s] = d.tracks();
    assert_eq!(v, ["Video 1", "Video 2", "Video 3", "Video 4", "Video 5"]);
    assert_eq!(a, ["Audio 1", "Audio 2", "Audio 3", "Audio 4"]);
    assert_eq!(s, ["Submix 1"]);
    let q = d.app().session.active_sequence().unwrap().clone();
    assert!(q.video_tracks[1].items.is_empty() && q.video_tracks[2].items.is_empty(), "the new tracks are after Video 1");
    assert_eq!(q.video_tracks[3].items[0].id, on_v2, "what was on Video 2 moved up to Video 4");
    use filmcraft_engine::project::AudioChannels;
    assert_eq!((q.audio_tracks[0].channels, q.audio_tracks[0].items.len()), (AudioChannels::Mono, 0));
    assert_eq!(q.submix_tracks[0].channels, AudioChannels::Surround51);

    // with a submix track in the sequence its placement can be chosen too
    d.ok("ui.menu.invoke", json!({"id": "sequence.addTracks"}));
    d.frames(3);
    let inspection = d.ok("ui.inspect", json!({}));
    let dialog = inspection["dialogs"].as_array().unwrap().iter().find(|dialog| dialog["key"] == "addTracks").unwrap();
    assert_eq!(dialog["fields"]["submix.placement"], "1", "new tracks default after the existing submix track");
    // Cancel and Escape add nothing; neither does OK with every amount at 0
    d.click("addTracks.cancel");
    assert!(d.ids("addTracks.").is_empty());
    d.ok("ui.menu.invoke", json!({"id": "sequence.addTracks"}));
    d.frames(3);
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(d.ids("addTracks.").is_empty());
    d.ok("ui.menu.invoke", json!({"id": "sequence.addTracks"}));
    d.frames(3);
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"video.amount", "value":0}));
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"audio.amount", "value":0}));
    d.frames(2);
    d.click("addTracks.ok");
    assert!(d.ids("addTracks.").is_empty());
    assert_eq!(d.tracks(), [v, a, s]);
    assert!(d.app().ui.status.is_empty(), "{}", d.app().ui.status);
}

#[test]
fn delete_tracks_dialog_deletes_empty_tracks() {
    let mut d = Driver::demo();
    let before = d.exec("sequence.inspect", json!({}));
    let nv = before["video"].as_array().unwrap().len();
    let na = before["audio"].as_array().unwrap().len();
    let r = d.ok("ui.menu.invoke", json!({"id": "sequence.deleteTracks"}));
    assert_eq!(r["dialog"], "deleteTracks", "{r}");
    d.frames(3);
    let ids = d.ids("deleteTracks.");
    for id in ["deleteTracks.video", "deleteTracks.audio", "deleteTracks.video.target", "deleteTracks.audio.target", "deleteTracks.ok", "deleteTracks.cancel"] {
        assert!(ids.iter().any(|i| i == id), "{id} missing: {ids:?}");
    }
    assert_eq!(keyed(&mut d, "deleteTracks.ok")["enabled"], false);
    for field in ["video", "audio"] {
        d.ok("ui.dialog.set", json!({"dialog":"top", "field":field, "value":true}));
        d.frames(1);
    }
    assert_eq!(keyed(&mut d, "deleteTracks.ok")["enabled"], true);
    d.ok("ui.dialog.confirm", json!({"dialog":"top"}));
    d.frames(3);
    assert!(d.ids("deleteTracks.").is_empty(), "dialog closed");
    let after = d.exec("sequence.inspect", json!({}));
    let (nv2, na2) = (after["video"].as_array().unwrap().len(), after["audio"].as_array().unwrap().len());
    assert!(nv2 < nv && na2 < na, "empty tracks deleted: {nv}->{nv2}, {na}->{na2}");
    // Cancel leaves the sequence alone
    d.ok("ui.menu.invoke", json!({"id": "sequence.deleteTracks"}));
    d.frames(3);
    d.click("deleteTracks.video");
    d.click("deleteTracks.cancel");
    assert_eq!(d.exec("sequence.inspect", json!({}))["video"].as_array().unwrap().len(), nv2);
}

#[test]
fn through_edits_are_marked_on_the_timeline() {
    let mut d = Driver::demo();
    d.exec("playhead.set", json!({"frame": 30}));
    d.exec("sequence.addEditAllTracks", json!({}));
    d.frames(3);
    assert!(d.ids("timeline.throughEdit.").is_empty(), "hidden until Show Through Edits");
    d.ok("ui.menu.invoke", json!({"id": "sequence.showThroughEdits"}));
    d.frames(3);
    let marks = d.ids("timeline.throughEdit.");
    assert!(marks.len() >= 2, "V1 + A1 marks: {marks:?}");
    d.exec("sequence.joinThroughEdits", json!({"all": true}));
    d.frames(3);
    assert!(d.ids("timeline.throughEdit.").is_empty(), "joined");
}

#[test]
fn markers_panel_colour_filter() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    d.exec("markers.add", json!({"frame": 10, "name": "green"}));
    d.exec("markers.add", json!({"frame": 20, "name": "red", "color": "Rose"}));
    d.ok("ui.panel.show", json!({"panel": "Markers"}));
    d.frames(3);
    assert_eq!(d.ids("markers.row.").len(), 2);
    assert!(d.ids("markers.filter.").len() >= 7);
    d.click("markers.filter.Rose");
    d.frames(2);
    assert_eq!(d.ids("markers.row.").len(), 1, "red hidden");
    let m = d.ok("ui.menu.list", json!({}));
    let show_all = m.as_array().unwrap().iter().find(|i| i["id"] == "markers.showAllMarkerColors").unwrap().clone();
    assert_eq!(show_all["enabled"], json!(true));
    d.ok("ui.menu.invoke", json!({"id": "markers.showAllMarkerColors"}));
    d.frames(3);
    assert_eq!(d.ids("markers.row.").len(), 2);
}

/// #4325: the Markers panel's colour filter reaches the Timeline and the monitors, as in Premiere:
/// a hidden marker is neither drawn nor clickable there and snapping ignores it, until a marker is
/// added in its colour.
#[test]
fn hidden_marker_colours_leave_the_timeline_and_the_monitors() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let green = d.exec("markers.add", json!({"frame": 100, "name": "green"}))["marker"].as_u64().unwrap();
    let red = d.exec("markers.add", json!({"frame": 200, "name": "red", "color": "Rose"}))["marker"].as_u64().unwrap();
    d.exec("source.open", json!({"item": 5}));
    let cue = d.exec("markers.add", json!({"target": "source", "name": "cue", "color": "Rose"}))["marker"].as_u64().unwrap();
    d.ok("ui.panel.show", json!({"panel": "Markers"}));
    d.frames(4);
    let (timeline, program, source) = (format!("timeline.marker.{red}"), format!("program.marker.{red}"), format!("source.marker.{cue}"));
    assert!(d.ids("timeline.marker.").contains(&timeline));
    assert!(d.ids("program.marker.").contains(&program));
    assert!(d.ids("source.marker.").contains(&source));

    let flag = d.ok("ui.elements", json!({"prefix": timeline.clone()}))[0]["rect"].clone();
    let (x, y) = (flag[0].as_f64().unwrap() + flag[2].as_f64().unwrap() / 2.0, flag[1].as_f64().unwrap() + flag[3].as_f64().unwrap() / 2.0);
    let time = d.app().session.sequence_rate().tick_of(200);
    // Shift-dragging the playhead along the ruler, to just beside the flag
    let drag = |d: &mut Driver| {
        d.ok("ui.drag", json!({"from": {"x": x + 60.0, "y": y}, "to": {"x": x + 2.0, "y": y}, "modifiers": {"shift": true}}));
        d.frames(4);
        d.app().session.playhead()
    };
    assert_eq!(drag(&mut d), time, "a shown marker snaps");
    d.snapshot("marker-filter-shown", "");

    d.click("markers.filter.Rose");
    d.frames(3);
    d.snapshot("marker-filter-hidden", "");
    assert!(!d.ids("timeline.marker.").contains(&timeline), "not on the Timeline");
    assert!(!d.ids("program.marker.").contains(&program), "not in the Program monitor");
    assert!(!d.ids("source.marker.").contains(&source), "not in the Source monitor");
    assert!(d.ids("timeline.marker.").contains(&format!("timeline.marker.{green}")), "other colours stay");
    assert!(d.ids("program.marker.").contains(&format!("program.marker.{green}")), "other colours stay");
    assert_ne!(drag(&mut d), time, "a hidden marker neither snaps nor catches the press");

    // adding a marker in the hidden colour shows the colour again everywhere
    d.exec("markers.add", json!({"frame": 300, "color": "Rose"}));
    d.frames(3);
    assert!(d.app().session.state.hidden_marker_colors.is_empty());
    assert!(d.ids("timeline.marker.").contains(&timeline));
    assert!(d.ids("source.marker.").contains(&source));
}

/// #695: a marker on the Timeline could not be cleared: with snapping off a click on it left the
/// playhead on the frame under the pointer, not on the marker Clear Selected Marker looks for, and
/// right-clicking it opened the clip menu.
#[test]
fn a_clicked_timeline_marker_can_be_cleared() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let first = d.exec("markers.add", json!({"frame": 30}))["marker"].as_u64().unwrap();
    let second = d.exec("markers.add", json!({"frame": 90}))["marker"].as_u64().unwrap();
    d.exec("sequence.snap", json!({"on": false}));
    d.exec("playhead.set", json!({"frame": 0}));
    // zoomed out so that a few px beside a marker is another frame
    let v = &mut d.app().ui.timeline.time;
    (v.points_per_second, v.start) = (60.0, filmcraft_time::Tick::ZERO);
    d.frames(4);
    let markers = |d: &mut Driver| d.app().session.active_sequence().unwrap().markers.iter().map(|m| m.id.0).collect::<Vec<_>>();
    d.ok("ui.click", json!({"id": format!("timeline.marker.{first}"), "fx": 0.95}));
    d.frames(2);
    d.exec("markers.clearCurrent", json!({}));
    assert_eq!(markers(&mut d), vec![second], "the clicked marker is cleared");
    d.ok("ui.click", json!({"id": format!("timeline.marker.{second}"), "fx": 0.95, "button": "right"}));
    d.frames(3);
    d.click("timeline.markerMenu.markers.clearCurrent");
    assert!(markers(&mut d).is_empty(), "cleared from its context menu");
}

#[test]
fn shift_semicolon_goes_to_the_next_gap() {
    let mut d = Driver::demo();
    d.exec("markers.markIn", json!({"frame": 48}));
    d.exec("markers.markOut", json!({"frame": 71}));
    d.exec("sequence.lift", json!({}));
    d.exec("playhead.set", json!({"frame": 0}));
    // the key a US layout sends for Shift+; is `:`
    d.harness.input_mut().events.push(egui::Event::Key {
        key: egui::Key::Colon,
        physical_key: Some(egui::Key::Semicolon),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::SHIFT,
    });
    d.frames(3);
    let ph = d.exec("sequence.inspect", json!({}))["playhead"].clone();
    let want = d.exec("playhead.set", json!({"frame": 48}))["time"].clone();
    assert_eq!(ph, want);
}

fn first_movie(v: &Value) -> Option<u64> {
    match v {
        Value::Object(m) => {
            if let Some(id) = m.get("item").and_then(Value::as_u64)
                && m.get("type").and_then(Value::as_str) == Some("Movie")
            {
                return Some(id);
            }
            m.values().find_map(first_movie)
        }
        Value::Array(a) => a.iter().find_map(first_movie),
        _ => None,
    }
}

/// On-screen x of a clip's in and out edges in the timeline (not clipped to the panel).
fn clip_span(d: &mut Driver, clip: u64) -> (f64, f64) {
    let x = |d: &mut Driver, edge: &str| d.ok("ui.timeline.locate", json!({"clip": clip, "edge": edge}))["x"].as_f64().expect("x");
    (x(d, "in"), x(d, "out"))
}

#[test]
fn new_empty_sequence_fits_its_first_clip() {
    let mut d = Driver::demo();
    let project = d.exec("project.inspect", json!({}));
    let item = first_movie(&project).expect("a movie in the demo project");
    // an empty sequence fits its 1 s minimum; the clip placed into it afterwards is fitted again
    d.exec("file.newSequence", json!({"name": "Empty"}));
    d.frames(30);
    let clip = d.exec("timeline.place", json!({"item": item, "track": "V1", "seconds": 0}))["clips"][0].as_u64().expect("clip");
    d.frames(60);
    let (x_in, x_out) = clip_span(&mut d, clip);
    assert!(x_out < 1600.0 && x_out - x_in > 500.0, "clip spans x {x_in}..{x_out}: not fitted to the 1600 px window");

    // a zoom chosen while the sequence is still empty is kept
    d.exec("file.newSequence", json!({"name": "Zoomed"}));
    d.frames(30);
    d.ok("ui.set", json!({"timeline": {"pps": 300.0}}));
    d.frames(30);
    let clip = d.exec("timeline.place", json!({"item": item, "track": "V1", "seconds": 0}))["clips"][0].as_u64().expect("clip");
    d.frames(60);
    let secs = d.exec("sequence.inspect", json!({}))["video"][0]["items"][0]["duration"].as_f64().expect("duration") / 254_016_000_000.0;
    let (x_in, x_out) = clip_span(&mut d, clip);
    assert!(((x_out - x_in) - (secs * 300.0 - 4.0)).abs() < 2.0, "zoom not kept: {} px for {secs} s at 300 px/s", x_out - x_in);
}

#[test]
fn later_clips_keep_the_zoom_once_the_sequence_has_content() {
    let mut d = Driver::demo();
    let project = d.exec("project.inspect", json!({}));
    let item = first_movie(&project).expect("a movie in the demo project");
    d.exec("file.newSequence", json!({"name": "Grows"}));
    d.frames(30);
    d.exec("timeline.place", json!({"item": item, "track": "V1", "seconds": 0}));
    d.frames(60);
    // the editor zooms in; a second clip arriving must not re-fit (only the first clip into an
    // empty sequence does)
    d.ok("ui.set", json!({"timeline": {"pps": 300.0}}));
    d.frames(30);
    let end = d.exec("sequence.inspect", json!({}))["duration"].as_f64().expect("duration") / 254_016_000_000.0;
    let clip = d.exec("timeline.place", json!({"item": item, "track": "V2", "seconds": end}))["clips"][0].as_u64().expect("clip");
    d.frames(60);
    let q = d.exec("sequence.inspect", json!({}));
    let secs = q["video"][1]["items"][0]["duration"].as_f64().expect("duration") / 254_016_000_000.0;
    let (x_in, x_out) = clip_span(&mut d, clip);
    assert!(((x_out - x_in) - (secs * 300.0 - 4.0)).abs() < 2.0, "zoom changed: {} px for {secs} s at 300 px/s", x_out - x_in);
}

impl Driver {
    /// A clipboard shortcut as Windows and Linux deliver it: egui-winit sends Ctrl+C/X/V as
    /// `Event::Copy`/`Cut`/`Paste`, not as a key press (#199).
    fn clipboard_shortcut(&mut self, ev: egui::Event, modifiers: egui::Modifiers) {
        self.harness.input_mut().events.extend([egui::Event::ModifiersChanged(modifiers), ev]);
        self.frames(1);
        self.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        self.frames(2);
    }

    /// Names of every clip in the active sequence's video tracks.
    fn video_clip_names(&mut self) -> Vec<String> {
        let q = self.app().session.active_sequence().unwrap();
        q.video_tracks.iter().flat_map(|t| t.items.iter().map(|i| i.name.clone())).collect()
    }
}

#[test]
fn ctrl_c_and_ctrl_v_copy_and_paste_clips() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"focused": "Timeline"}));
    let q = d.app().session.active_sequence().unwrap().clone();
    let first = q.video_tracks[0].items[0].clone();
    let end = q.video_tracks.iter().chain(&q.audio_tracks).flat_map(|t| t.items.iter().map(|i| i.end())).max().unwrap();
    let copies = |d: &mut Driver| d.video_clip_names().iter().filter(|n| **n == first.name).count();
    let before = copies(&mut d);
    d.exec("timeline.select", json!({"clips": [first.id.0]}));

    d.clipboard_shortcut(egui::Event::Copy, egui::Modifiers::COMMAND);
    assert!(!d.app().session.state.clipboard.is_empty(), "Ctrl+C copies the selected clip");

    d.exec("playhead.set", json!({"time": end.0}));
    d.clipboard_shortcut(egui::Event::Paste(first.name.clone()), egui::Modifiers::COMMAND);
    assert_eq!(copies(&mut d), before + 1, "Ctrl+V pastes it at the playhead");
}

#[test]
fn ctrl_x_cuts_clips() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"focused": "Timeline"}));
    let first = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].clone();
    d.exec("timeline.select", json!({"clips": [first.id.0]}));
    d.clipboard_shortcut(egui::Event::Cut, egui::Modifiers::COMMAND);
    assert!(!d.app().session.state.clipboard.is_empty());
    assert!(d.app().session.active_sequence().unwrap().find_item(first.id).is_none(), "the cut clip leaves the timeline");
}

/// The width field and footer stay the same distance apart as the aspect ratio changes.
#[test]
fn sequence_settings_hold_width_while_editing_dimensions() {
    let mut d = Driver::demo();
    d.ok("ui.menu.invoke", json!({"id": "sequence.settings"}));
    d.frames(10);
    let span = |d: &mut Driver| {
        let left = keyed(d, "sequenceSettings.width")["rect"][0].as_f64().unwrap();
        let right = keyed(d, "sequenceSettings.cancel")["rect"][0].as_f64().unwrap();
        right - left
    };
    let initial = span(&mut d);
    for (field, value) in [("width", 1), ("width", 1234), ("height", 1), ("height", 720), ("width", 1280)] {
        d.ok("ui.dialog.set", json!({"dialog":"top", "field":field, "value":value}));
        d.frames(5);
        let current = span(&mut d);
        assert!((current - initial).abs() <= 1.0, "{field}={value}: {initial} to {current}");
    }
    d.click("sequenceSettings.cancel");
}

/// OK applies the dialog in one undo step: a new timebase (29.97 starts on drop-frame timecode), a
/// smaller frame with the clips' Motion scaled to match, and Maximum Render Quality.
#[test]
fn sequence_settings_dialog_applies_in_one_undo_step() {
    let mut d = Driver::demo();
    let before = (*d.app().session.project).clone();
    let motion = |d: &mut Driver| {
        let q = d.app().session.active_sequence().unwrap();
        let m = q.video_tracks.iter().flat_map(|t| &t.items).find_map(|i| i.effect("motion")).unwrap().clone();
        match (&m.param("position").unwrap().value, &m.param("scale").unwrap().value) {
            (filmcraft_engine::project::ParamValue::Vec2(p), filmcraft_engine::project::ParamValue::Float(s)) => (p.x, p.y, *s),
            _ => panic!("Motion has a point and a number"),
        }
    };
    let (x0, y0, s0) = motion(&mut d);
    d.ok("ui.menu.invoke", json!({"id": "sequence.settings"}));
    // the window sizes itself over its first frames; click once it has settled
    d.frames(10);
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"timebase", "value":"30000/1001"}));
    d.frames(2);
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"videoDisplay", "value":"feet35"}));
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"width", "value":1280}));
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"height", "value":720}));
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"maxRenderQuality", "value":true}));
    d.ok("ui.dialog.confirm", json!({"dialog":"top"}));
    d.frames(3);
    assert!(d.ids("sequenceSettings.").is_empty(), "dialog closed");
    let st = d.app().session.active_sequence().unwrap().settings.clone();
    assert_eq!((st.width, st.height, st.frame_rate), (1280, 720, filmcraft_engine::time::FrameRate::FPS_29_97));
    assert!(st.max_render_quality);
    assert!(st.drop_frame, "the drop-frame choice the 29.97 timebase made stays with the film display");
    assert_eq!(st.display, filmcraft_engine::time::TimeDisplay::Feet35);
    let (x1, y1, s1) = motion(&mut d);
    let k = 2.0 / 3.0;
    assert!((x1 - x0 * k).abs() < 1e-9 && (y1 - y0 * k).abs() < 1e-9 && (s1 - s0 * k).abs() < 1e-9, "{x0},{y0},{s0} -> {x1},{y1},{s1}");
    d.exec("edit.undo", json!({}));
    assert_eq!(*d.app().session.project, before, "one undo step for the whole dialog");
    // a display-only change keeps a non-drop-frame choice
    d.exec("sequence.settings", json!({"fps": 30_000.0 / 1001.0, "dropFrame": false}));
    d.ok("ui.menu.invoke", json!({"id": "sequence.settings"}));
    d.frames(10);
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"videoDisplay", "value":"feet16"}));
    d.ok("ui.dialog.confirm", json!({"dialog":"top"}));
    d.frames(3);
    let st = d.app().session.active_sequence().unwrap().settings.clone();
    assert_eq!((st.display, st.drop_frame), (filmcraft_engine::time::TimeDisplay::Feet16, false));
}

/// On a drop-frame sequence, Non Drop-Frame Timecode chosen before Frames is kept with Frames; Frames chosen straight
/// from drop-frame keeps drop-frame.
#[test]
fn sequence_settings_keep_a_timecode_choice_made_before_frames() {
    let mut d = Driver::demo();
    d.exec("sequence.settings", json!({"fps": 29.97, "dropFrame": true, "videoDisplay": "timecode"}));
    for (choices, drop_frame) in [(&["ndf", "frames"][..], false), (&["frames"][..], true)] {
        d.exec("sequence.settings", json!({"dropFrame": true, "videoDisplay": "timecode"}));
        d.ok("ui.menu.invoke", json!({"id": "sequence.settings"}));
        d.frames(10);
        for choice in choices {
            d.ok("ui.dialog.set", json!({"dialog": "top", "field": "videoDisplay", "value": choice}));
            d.frames(2);
        }
        d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
        d.frames(3);
        let st = d.app().session.active_sequence().unwrap().settings.clone();
        assert_eq!(st.display, filmcraft_engine::time::TimeDisplay::Frames, "{choices:?}");
        assert_eq!(st.drop_frame, drop_frame, "{choices:?}");
    }
}

/// Sequence Settings opened for one sequence does not apply to another made active while it is open: OK says so and
/// the form stays open.
#[test]
fn sequence_settings_refuse_another_active_sequence() {
    let mut d = Driver::demo();
    let first = d.app().session.state.active_sequence.unwrap();
    let width = d.app().session.active_sequence().unwrap().settings.width;
    d.ok("ui.menu.invoke", json!({"id": "sequence.settings"}));
    d.frames(10);
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "width", "value": width / 2}));
    d.exec("file.newSequence", json!({"name": "Other"}));
    assert_ne!(d.app().session.state.active_sequence, Some(first), "the new sequence is active");
    let other_width = d.app().session.active_sequence().unwrap().settings.width;
    d.call("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert!(!d.ids("sequenceSettings.").is_empty(), "the form stays open");
    assert_eq!(d.app().session.active_sequence().unwrap().settings.width, other_width, "the other sequence keeps its size");
    assert_eq!(d.app().session.project.sequence(first).unwrap().settings.width, width);
}

/// The General tab's Sequence Name renames the sequence (its Project panel item) together with
/// the other settings, in the same undo step; a blank name keeps the old one.
#[test]
fn sequence_settings_dialog_renames_the_sequence() {
    let mut d = Driver::demo();
    let id = d.app().session.state.active_sequence.unwrap();
    let name = |d: &mut Driver| d.app().session.project.item(id).unwrap().name.clone();
    assert_eq!(name(&mut d), "Main Edit");
    d.ok("ui.menu.invoke", json!({"id": "sequence.settings"}));
    d.frames(10);
    assert_eq!(d.value("sequenceSettings.name"), "Main Edit");
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"name", "value":"Rough Cut"}));
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"maxRenderQuality", "value":true}));
    d.frames(2);
    d.ok("ui.dialog.confirm", json!({"dialog":"top"}));
    d.frames(3);
    assert!(d.ids("sequenceSettings.").is_empty(), "dialog closed");
    assert_eq!(name(&mut d), "Rough Cut");
    assert!(d.app().session.active_sequence().unwrap().settings.max_render_quality);
    d.exec("edit.undo", json!({}));
    assert_eq!(name(&mut d), "Main Edit", "one undo step for the name and the settings");
    assert!(!d.app().session.active_sequence().unwrap().settings.max_render_quality);
    // a blank name changes nothing
    let history = d.app().session.history.undo.len();
    d.ok("ui.menu.invoke", json!({"id": "sequence.settings"}));
    d.frames(10);
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"name", "value":"   "}));
    d.frames(2);
    d.ok("ui.dialog.confirm", json!({"dialog":"top"}));
    assert_eq!(name(&mut d), "Main Edit");
    assert_eq!(d.app().session.history.undo.len(), history);
}

/// #1824: right-clicking a sequence in the Project panel offers Sequence Settings…, which opens the
/// dialog on that sequence even when another one is active in the Timeline (it opens it first).
#[test]
fn project_panel_sequence_menu_opens_its_settings() {
    let mut d = Driver::demo();
    let main = d.app().session.state.active_sequence.unwrap();
    let vertical = d.exec("file.newSequence", json!({"name": "Vertical", "width": 1080, "height": 1920}))["sequence"].as_u64().expect("sequence id");
    d.exec("sequence.open", json!({"item": main.0}));
    assert_eq!(d.app().session.state.active_sequence, Some(main));
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.exec("project.view.set", json!({"view": "list"}));
    d.frames(4);
    let row = format!("project.item.{vertical}");
    assert!(d.ids(&row).contains(&row), "{:?}", d.ids("project.item."));
    d.ok("ui.click", json!({"id": row, "button": "right"}));
    d.frames(3);
    d.click("project.itemMenu.sequenceSettings");
    d.frames(3);
    let inspection = d.ok("ui.inspect", json!({}));
    let dialog = inspection["dialogs"].as_array().unwrap().iter().find(|dialog| dialog["key"] == "sequenceSettings").unwrap();
    assert_eq!(dialog["fields"]["name"], "Vertical");
    assert_eq!(dialog["fields"]["width"], 1080);
    assert_eq!(dialog["fields"]["height"], 1920);
    assert_eq!(d.app().session.state.active_sequence.map(|i| i.0), Some(vertical));
}

/// File ▸ New ▸ Sequence… (Cmd+N) made a default sequence at once; it opens New Sequence: the
/// Sequence Settings dialog from the default settings, named like the command would name it, with
/// a Tracks tab. OK makes the sequence with what was chosen (one undo step); Cancel makes none.
#[test]
fn new_sequence_opens_its_dialog() {
    let mut d = Driver::demo();
    let sequences = |d: &mut Driver| d.app().session.project.sequences().count();
    let n0 = sequences(&mut d);
    let r = d.ok("ui.menu.invoke", json!({"id": "file.newSequence"}));
    assert_eq!(r["dialog"], "newSequence", "{r}");
    d.frames(10);
    assert_eq!(sequences(&mut d), n0, "nothing is made before OK");
    assert!(d.ids("sequenceSettings.tab.").iter().any(|i| i == "sequenceSettings.tab.tracks"));
    assert!(d.ids("sequenceSettings.tab.color").is_empty(), "New Sequence has General and Tracks");
    d.click("sequenceSettings.tab.tracks");
    d.snapshot("new-sequence-tracks", "sequenceSettings.");
    // set the draft as typing would: a vertical 30 fps sequence with 2 video and 4 audio tracks
    for (field, value) in [
        ("name", json!("Shorts")),
        ("width", json!(1080)),
        ("height", json!(1920)),
        ("timebase", json!("30/1")),
        ("tracks.video", json!(2)),
        ("tracks.audio", json!(4)),
        ("maxRenderQuality", json!(true)),
    ] {
        d.ok("ui.dialog.set", json!({"dialog":"top", "field":field, "value":value}));
    }
    d.frames(2);
    d.ok("ui.dialog.confirm", json!({"dialog":"top"}));
    d.frames(3);
    assert!(d.ids("sequenceSettings.").is_empty(), "dialog closed");
    assert_eq!(sequences(&mut d), n0 + 1);
    let id = d.app().session.state.active_sequence.unwrap();
    assert_eq!(d.app().session.project.item(id).unwrap().name, "Shorts", "the new sequence is the open one");
    let q = d.app().session.active_sequence().unwrap().clone();
    assert_eq!((q.settings.width, q.settings.height, q.settings.frame_rate), (1080, 1920, filmcraft_engine::time::FrameRate::FPS_30));
    assert_eq!((q.video_tracks.len(), q.audio_tracks.len()), (2, 4));
    assert!(q.settings.max_render_quality);
    d.exec("edit.undo", json!({}));
    assert_eq!(sequences(&mut d), n0, "one undo step");
    // Cancel makes nothing
    d.ok("ui.menu.invoke", json!({"id": "file.newSequence"}));
    d.frames(10);
    d.click("sequenceSettings.cancel");
    assert_eq!(sequences(&mut d), n0);
    // with params (a clip, an agent) the command still makes the sequence directly
    d.ok("ui.menu.invoke", json!({"id": "file.newSequence", "params": {"name": "Direct"}}));
    d.frames(2);
    assert_eq!(sequences(&mut d), n0 + 1);
    // and Sequence Settings… is still the active sequence's dialog, with its three tabs
    d.ok("ui.menu.invoke", json!({"id": "sequence.settings"}));
    d.frames(10);
    assert_eq!(element_value(&mut d, "sequenceSettings.name"), "Direct");
    assert!(d.ids("sequenceSettings.tab.color").iter().any(|i| i == "sequenceSettings.tab.color"));
    d.click("sequenceSettings.cancel");
}

/// Video Previews' Configure… follows the preview file format and Reset the preview height, on their rows, and both
/// refuse while FilmCraft has no preview codec options or separate preview size: disabled, as their rows are.
#[test]
fn sequence_settings_preview_buttons_sit_on_their_rows_and_refuse() {
    let mut d = Driver::demo();
    d.ok("ui.menu.invoke", json!({"id": "sequence.settings"}));
    d.frames(10);
    // `ui.elements` rects are [x, y, width, height].
    let rect = |e: &Value| {
        let r: Vec<f32> = e["rect"].as_array().into_iter().flatten().filter_map(|v| v.as_f64().map(|v| v as f32)).collect();
        egui::Rect::from_min_size(egui::pos2(r[0], r[1]), egui::vec2(r[2], r[3]))
    };
    for (button, row) in
        [("sequenceSettings.configurePreview", "sequenceSettings.previewFormat"), ("sequenceSettings.resetPreviewSize", "sequenceSettings.previewHeight")]
    {
        let shown = keyed(&mut d, button);
        assert_eq!(shown["enabled"], false, "{button} is offered but refuses");
        let b = rect(&shown);
        let r = rect(&keyed(&mut d, row));
        assert!(b.left() >= r.right() - 1.0, "{button} {b:?} follows {row}'s value {r:?}");
        assert!(b.top() < r.bottom() && r.top() < b.bottom(), "{button} {b:?} is on {row}'s line {r:?}");
    }
    d.click("sequenceSettings.cancel");
}

#[test]
fn timeline_marker_label_edits_only_the_clicked_marker_and_is_undoable() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let target = d.exec("markers.add", json!({"frame":30,"name":"Review","comment":"Keep this note"}))["marker"].as_u64().unwrap();
    d.exec("markers.add", json!({"frame":90,"name":"Other","color":"Rose"}));
    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("timeline.select", json!({"clips":[clip.0]}));
    let before = d.app().session.active_sequence().unwrap().clone();
    let undo = d.app().session.history.undo.len();
    d.right_marker(target, false);
    assert!(d.ids("timeline.markerMenu.").contains(&"timeline.markerMenu.label".into()), "a marker needs its own Label menu");
    d.click("timeline.markerMenu.label");
    assert_eq!(d.ids("timeline.markerMenu.color.").len(), filmcraft_project::Label::ALL.len());
    d.snapshot("marker-colour-menu", "timeline.markerMenu.");
    d.click("timeline.markerMenu.color.Blue");
    let mut expected = before.clone();
    expected.markers.iter_mut().find(|m| m.id.0 == target).unwrap().color = filmcraft_project::Label::Blue;
    let actual = d.app().session.active_sequence().unwrap().clone();
    assert_eq!(serde_json::to_value(&actual).unwrap(), serde_json::to_value(&expected).unwrap(), "only the chosen marker changes, not a selected clip");
    assert_eq!(d.app().session.history.undo.len(), undo + 1);
    d.exec("edit.undo", json!({}));
    assert_eq!(serde_json::to_value(d.app().session.active_sequence().unwrap()).unwrap(), serde_json::to_value(&before).unwrap());
    d.exec("edit.redo", json!({}));
    assert_eq!(serde_json::to_value(d.app().session.active_sequence().unwrap()).unwrap(), serde_json::to_value(&expected).unwrap());
}

#[test]
fn range_marker_end_flags_keep_their_owner_in_timeline_and_monitors() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let point = d.exec("markers.add", json!({"frame":10,"name":"Point"}))["marker"].as_u64().unwrap();
    let range = d.exec("markers.addRange", json!({"frame":30,"durationFrames":48,"name":"Split range","color":"#AB56CD"}))["marker"].as_u64().unwrap();
    assert!(d.ids(&format!("timeline.markerEnd.{point}")).is_empty());
    assert!(d.ids(&format!("program.markerEnd.{point}")).is_empty());
    d.snapshot("range-marker-timeline", "timeline.marker");
    d.snapshot("range-marker-program", "program.scrubBar");
    for (panel, menu) in [("timeline", "timeline.markerMenu.properties"), ("program", "monitor.markerMenu.properties")] {
        d.ok("ui.click", json!({"id":format!("{panel}.markerEnd.{range}"),"button":"right"}));
        d.frames(3);
        d.click(menu);
        assert_eq!(d.app().ui.marker_properties.as_ref().unwrap().marker, range);
        d.click("markerProperties.cancel");
    }
    // A zoomed ruler still shows the right half when the range's start is offscreen.
    let seq = d.app().session.active_sequence().unwrap();
    let marker = seq.markers.iter().find(|m| m.id.0 == range).unwrap();
    let middle = (marker.start.0 as f64 + marker.duration.0 as f64 / 2.0) / seq.duration().0 as f64;
    d.harness.state_mut().ui.program.time_zoom = Some([middle, 1.0]);
    d.frames(3);
    assert!(d.ids(&format!("program.marker.{range}")).is_empty());
    assert!(!d.ids(&format!("program.markerEnd.{range}")).is_empty());
    d.snapshot("range-marker-program-clipped", "program.scrubBar");
    d.exec("source.open", json!({"item":5}));
    let source = d.exec("markers.add", json!({"target":"source","time":filmcraft_time::TICKS_PER_SECOND,"durationFrames":48,"name":"Source range"}))["marker"]
        .as_u64()
        .unwrap();
    d.frames(3);
    d.snapshot("range-marker-source", "source.scrubBar");
    d.ok("ui.click", json!({"id":format!("source.markerEnd.{source}"),"button":"right"}));
    d.frames(3);
    d.click("monitor.markerMenu.properties");
    let draft = d.app().ui.marker_properties.as_ref().unwrap();
    assert_eq!(draft.marker, source);
    assert_eq!(draft.owner, filmcraft_ui_egui::panels::marker_properties::Owner::Source(5));
}

#[test]
fn a_range_marker_band_opens_its_menu_and_keeps_the_marker_identity() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let other = d.exec("markers.add", json!({"frame":30,"name":"Underneath","color":"Rose"}))["marker"].as_u64().unwrap();
    let target = d.exec("markers.addRange", json!({"frame":30,"durationFrames":48,"name":"Review range"}))["marker"].as_u64().unwrap();
    let before = d.app().session.active_sequence().unwrap().clone();
    d.right_marker(target, true);
    assert!(
        d.ids("timeline.markerMenu.").contains(&"timeline.markerMenu.markers.clearCurrent".into()),
        "right-clicking the range band must open the marker menu"
    );
    assert!(!d.ids("timeline.clipMenu.").iter().any(|id| id == "timeline.clipMenu.edit.cut"));
    d.exec("playhead.set", json!({"frame":0}));
    d.click("timeline.markerMenu.label");
    d.click("timeline.markerMenu.color.Yellow");
    let mut expected = before;
    expected.markers.iter_mut().find(|m| m.id.0 == target).unwrap().color = filmcraft_project::Label::Yellow;
    let actual = d.app().session.active_sequence().unwrap();
    assert_eq!(actual.markers.iter().find(|m| m.id.0 == other).unwrap().color, filmcraft_project::Label::Rose);
    assert_eq!(
        serde_json::to_value(actual).unwrap(),
        serde_json::to_value(&expected).unwrap(),
        "target the clicked id, even when starts coincide or the playhead changes"
    );
    d.snapshot("marker-range-colour", "timeline.markerRange.");
}

#[test]
fn markers_panel_label_refreshes_the_colour_filter_in_both_themes() {
    for theme in ["dark", "light"] {
        let mut d = Driver::demo();
        d.ok("ui.set", json!({"theme":theme}));
        d.exec("markers.clearAll", json!({}));
        let target = d.exec("markers.add", json!({"frame":30,"name":"Review colour"}))["marker"].as_u64().unwrap();
        d.exec("markers.filterColors", json!({"color":"Blue","visible":false}));
        d.ok("ui.panel.show", json!({"panel":"Markers"}));
        d.frames(3);
        d.ok("ui.click", json!({"id":format!("markers.row.{target}"),"button":"right"}));
        d.frames(3);
        d.click("markers.menu.label");
        assert_eq!(d.ids("markers.menu.color.").len(), filmcraft_project::Label::ALL.len());
        d.snapshot(&format!("marker-panel-label-{theme}"), "markers.menu.");
        let undo = d.app().session.history.undo.len();
        d.click("markers.menu.color.Blue");
        assert_eq!(d.app().session.active_sequence().unwrap().markers[0].color, filmcraft_project::Label::Blue);
        assert_eq!(d.app().session.history.undo.len(), undo + 1);
        assert!(d.ids("markers.row.").is_empty(), "the newly blue marker follows the existing filter");
        d.exec("edit.undo", json!({}));
        d.frames(3);
        assert_eq!(d.ids("markers.row."), vec![format!("markers.row.{target}")]);
    }
}

#[test]
fn timeline_clip_label_is_disabled_without_a_selected_clip() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    d.exec("timeline.select", json!({"clips":[]}));
    // empty space above the top video track, where no track row is (the ruler has a menu of its
    // own, #1535, and an empty spot in a row opens the gap menu)
    d.ok("ui.set", json!({"timeline": {"videoTrackHeight": 30.0}}));
    d.frames(3);
    d.ok("ui.click", json!({"id":"timeline.tracks","fx":0.5,"fy":0.02,"button":"right"}));
    d.frames(3);
    let enabled = |d: &mut Driver| {
        let elements = d.ok("ui.elements", json!({"prefix":"timeline.clipMenu.edit.label"}));
        elements[0]["enabled"].clone()
    };
    assert_eq!(enabled(&mut d), json!(false));
    let undo = d.app().session.history.undo.len();
    d.click("timeline.clipMenu.edit.label");
    assert!(d.ids("timeline.clipMenu.label.").is_empty());
    assert_eq!(d.app().session.history.undo.len(), undo);
    d.ok("ui.key", json!({"key":"Escape"}));
    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.ok("ui.click", json!({"id":format!("timeline.clip.{}",clip.0),"fx":0.5,"button":"right"}));
    d.frames(3);
    assert_eq!(enabled(&mut d), json!(true));
    d.click("timeline.clipMenu.edit.label");
    d.click("timeline.clipMenu.label.Blue");
    assert_eq!(d.app().session.active_sequence().unwrap().find_item(clip).unwrap().1.label, filmcraft_project::Label::Blue);
    assert!(d.app().session.active_sequence().unwrap().markers.is_empty());
}

/// New Sequence stays open when the engine rejects the frame size so the rest of the draft is not lost.
#[test]
fn new_sequence_stays_open_on_invalid_frame_size() {
    let mut d = Driver::demo();
    let n0 = d.app().session.project.sequences().count();
    d.ok("ui.menu.invoke", json!({"id": "file.newSequence"}));
    d.frames(10);
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"name", "value":"Keep Me"}));
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"width", "value":20000}));
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"height", "value":20000}));
    d.frames(2);
    d.click("sequenceSettings.ok");
    d.frames(2);
    let host = craft::ui::shell::WindowDialogs::of(&d.harness.ctx, &craft::ui::runtime::env::WindowKey::main());
    assert!(host.with(|host| {
        host.open_dialogs()
            .into_iter()
            .find(|dialog| dialog.key.as_deref() == Some("sequenceSettings"))
            .is_some_and(|dialog| matches!(host.held_state(dialog.id), Some(craft::ui::dialog::HeldOk::Refused(_))))
    }));
    assert_eq!(d.app().session.project.sequences().count(), n0, "nothing is made");
    assert!(!d.ids("sequenceSettings.").is_empty(), "dialog stays open: {}", d.app().ui.status);
    let inspection = d.ok("ui.inspect", json!({}));
    let dialog = inspection["dialogs"].as_array().unwrap().iter().find(|dialog| dialog["key"] == "sequenceSettings").unwrap();
    assert_eq!(dialog["fields"]["name"], "Keep Me");
    assert_eq!(dialog["fields"]["width"], 20000);
    assert_eq!(dialog["fields"]["height"], 20000);
}
