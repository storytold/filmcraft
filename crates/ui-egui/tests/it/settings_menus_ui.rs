//! The settings menus (the Timeline's and the monitors' wrench) stay open while options are
//! toggled, and close on a choice, an action or a click outside.

use crate::support::{Drive, Launch, driver};
use egui_kittest::kittest::Queryable;
use filmcraft_ui_egui::state::PlaybackRes;
use serde_json::json;

driver! {
    Driver;
    fn after_ok(&mut self) {
        self.frames(2);
    }
}

#[test]
fn the_timeline_settings_menu_stays_open_while_options_are_toggled() {
    let mut d = Driver::demo();
    d.ok("ui.click", json!({"id": "timeline.toggle.settings"}));
    d.frames(2);
    assert!(d.has("timeline.settings.showThumbnails"), "the menu opened");
    let before = d.harness.state().ui.timeline.show_thumbnails;
    d.ok("ui.click", json!({"id": "timeline.settings.showThumbnails"}));
    d.frames(2);
    assert_ne!(d.harness.state().ui.timeline.show_thumbnails, before, "the toggle took");
    assert!(d.has("timeline.settings.showThroughEdits"), "and the menu is still open");
    d.ok("ui.click", json!({"id": "timeline.settings.showThroughEdits"}));
    d.frames(2);
    assert!(d.has("timeline.settings.showThumbnails"), "still open after a second toggle");
    // a click outside closes it
    let elements = d.ok("ui.elements", json!({"prefix": "timeline.ruler"}));
    let ruler = elements.as_array().unwrap().iter().find(|element| element["id"] == "timeline.ruler").expect("ruler is visible");
    let rect = ruler["rect"].as_array().unwrap();
    let x = rect[0].as_f64().unwrap() + 0.9 * rect[2].as_f64().unwrap();
    let y = rect[1].as_f64().unwrap() + 0.5 * rect[3].as_f64().unwrap();
    d.ok("ui.click", json!({"x": x, "y": y}));
    d.frames(3);
    assert!(!d.has("timeline.settings.showThumbnails"), "a click away closes it");
}

/// The track sizes the window's tokens give, as the Timeline menu reads them (`TrackSizes::of(&Env::of(ui).tokens)`):
/// the theme the app's suite selection shows, resolved under its appearance and FilmCraft's `sizes.json`.
fn track_sizes(d: &Driver) -> craft::timeline::ui::stack::TrackSizes {
    let ctx = &d.harness.ctx;
    let app = d.harness.state();
    let system = craft::ui::runtime::env::system_appearance(ctx);
    let root = filmcraft_ui_egui::appearance::app_root_env(app, &system);
    let themes = craft::theme::builtins();
    let theme = themes.iter().find(|theme| &theme.id == root.theme_id()).expect("the app shows a built-in theme");
    // the headless window installs no app id, so no app's pins
    let tokens = craft::ui::style::UiTokens::of_theme(theme, root.appearance(ctx), None, &root.sizes);
    craft::timeline::ui::stack::TrackSizes::of(&tokens)
}

/// Expand All Tracks sets both kinds of track to a video track's default height, Minimize All Tracks to the least a
/// track can be.
#[test]
fn the_track_height_actions_set_both_heights_and_close_the_timeline_menu() {
    let mut d = Driver::demo();
    d.frames(2);
    let sizes = track_sizes(&d);
    for (action, height) in [("Expand All Tracks", sizes.video), ("Minimize All Tracks", sizes.least)] {
        d.ok("ui.click", json!({"id": "timeline.toggle.settings"}));
        d.frames(2);
        assert!(d.has("timeline.settings.showThumbnails"), "the menu opened for {action}");
        let before = d.harness.state().ui.timeline.video_track_h;
        d.harness.get_by_label(action).click();
        d.wait_until("the track height action to settle", |d| {
            let timeline = &d.harness.state().ui.timeline;
            let both_changed = if action == "Expand All Tracks" { timeline.video_track_h > before } else { timeline.video_track_h < before };
            both_changed && (timeline.video_track_h - timeline.audio_track_h).abs() < 0.1
        });
        let timeline = &d.harness.state().ui.timeline;
        if action == "Expand All Tracks" {
            assert_eq!((timeline.video_track_h, timeline.audio_track_h), (height, height), "{action} sets both kinds to its height");
        } else {
            // Minimize stops at each pane's layout minimum (the framework Timeline's video and audio panes differ in height)
            for (kind, shown) in [("video", timeline.video_track_h), ("audio", timeline.audio_track_h)] {
                assert!(shown >= height && shown < sizes.video, "{action}: {kind} tracks reach their layout minimum: {shown}");
            }
        }
        assert!(!d.has("timeline.settings.showThumbnails"), "{action} closes the menu");
    }
    assert!(sizes.least < sizes.video, "the premise: Minimize is smaller than Expand");
}

#[test]
fn the_monitor_wrench_stays_open_for_toggles_and_closes_on_a_display_choice() {
    let mut d = Driver::demo();
    d.ok("ui.click", json!({"id": "program.settings"}));
    d.frames(2);
    assert!(d.has("program.settings.showRulers"), "the menu opened");
    d.ok("ui.click", json!({"id": "program.settings.showRulers"}));
    d.frames(2);
    assert!(d.has("program.settings.showGuides"), "a toggle leaves it open");
    d.ok("ui.click", json!({"id": "program.settings.display.composite"}));
    d.frames(3);
    assert!(!d.has("program.settings.showGuides"), "a display mode is a choice and closes it");
}

#[test]
fn a_resolution_choice_and_clear_guides_close_each_monitors_wrench() {
    for monitor in ["program", "source"] {
        let mut d = Driver::demo();
        d.ok("ui.menu.invoke", json!({"id": "source.open", "params": {"item": 5}}));
        let view = |d: &Driver| {
            let ui = &d.harness.state().ui;
            if monitor == "program" { ui.program.clone() } else { ui.source.clone() }
        };
        for (submenu, key, name) in [("Playback Resolution", "playbackRes.quarter", "playback"), ("Paused Resolution", "pausedRes.eighth", "paused")] {
            d.ok("ui.click", json!({"id": format!("{monitor}.settings")}));
            d.frames(2);
            d.harness.get_by_label(submenu).click();
            d.frames(3);
            d.ok("ui.click", json!({"id": format!("{monitor}.settings.{key}")}));
            d.frames(3);
            let v = view(&d);
            let (got, want) = if name == "playback" { (v.res, PlaybackRes::Quarter) } else { (v.paused_res, PlaybackRes::Eighth) };
            assert_eq!(got, want, "{monitor} {name} resolution");
            assert!(!d.has(&format!("{monitor}.settings.showGuides")), "{monitor}: a {name} resolution closes the menu");
        }
        // Clear Guides is only offered while guides exist
        d.ok("ui.menu.invoke", json!({"id": "view.addGuide", "params": {"monitor": monitor, "position": 0.5}}));
        d.ok("ui.click", json!({"id": format!("{monitor}.settings")}));
        d.frames(2);
        assert!(d.has(&format!("{monitor}.settings.clearGuides")), "{monitor}: Clear Guides is offered with a guide");
        d.ok("ui.click", json!({"id": format!("{monitor}.settings.clearGuides")}));
        d.frames(3);
        assert!(view(&d).guides.is_empty(), "{monitor}: the guides are gone");
        assert!(!d.has(&format!("{monitor}.settings.showGuides")), "{monitor}: Clear Guides closes the menu");
    }
}
