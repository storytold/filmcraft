//! Headless UI tests for responsive header layout (#4891): the in-window menu bar must never
//! collide with the right-hand cluster (Discord, workspace switcher, quick actions) on narrow
//! windows or localized UIs, and every menu must remain reachable via the overflow button.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, demo_session, driver, start};
use egui_kittest::Harness;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::i18n::Language;
use filmcraft_ui_egui::menus::MENUS;
use serde_json::json;

const H: f32 = 980.0;

const RIGHT_CLUSTER_IDS: [&str; 9] = [
    "header.discord",
    "header.workspaceName",
    "header.workspaces",
    "header.appearance",
    "header.quickExport",
    "header.notifications",
    "header.search",
    "header.volume",
    "header.fullscreen",
];

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn open_with(width: f32, language: Language, show_menu_bar: bool) -> Self {
        let s = demo_session();
        let (tx, rx) = channel();
        let mut app = FilmcraftApp::new(s).with_control(rx);
        app.ui.language = language;
        app.ui.show_menu_bar = show_menu_bar;
        let b = Harness::builder().with_size(egui::vec2(width, H)).with_max_steps(10_000);
        let harness = build(b, app);
        start(Driver { harness, tx })
    }
}

fn right_cluster_min_x(d: &Driver) -> f32 {
    d.harness.state().auto.query("header.").into_iter().filter(|e| RIGHT_CLUSTER_IDS.contains(&e.id.as_str())).map(|e| e.rect[0]).fold(f32::INFINITY, f32::min)
}

fn menu_elements(d: &Driver) -> Vec<(String, [f32; 4])> {
    d.harness.state().auto.query("menu.").into_iter().map(|e| (e.id.clone(), e.rect)).collect()
}

fn assert_no_header_overlap(d: &Driver, context: &str) {
    let cluster_left = right_cluster_min_x(d);
    assert!(cluster_left.is_finite(), "{context}: no right-cluster elements registered");
    let menus = menu_elements(d);
    assert!(!menus.is_empty(), "{context}: no menu elements registered");
    for (id, rect) in &menus {
        let right = rect[0] + rect[2];
        assert!(right <= cluster_left, "{context}: {id} ends at {right:.1} which overlaps the right-hand cluster starting at {cluster_left:.1}");
    }
    // Also check mode tabs do not overlap the menu bar or right cluster.
    let mode_max_x = d.harness.state().auto.query("header.mode.").into_iter().map(|e| e.rect[0] + e.rect[2]).fold(f32::NEG_INFINITY, f32::max);
    assert!(mode_max_x <= cluster_left, "{context}: mode tabs end at {mode_max_x:.1} past right cluster at {cluster_left:.1}");
}

#[test]
fn narrow_spanish_windows_never_overlap_and_keep_all_menus_reachable() {
    for width in [940.0, 1100.0] {
        let mut d = Driver::open_with(width, Language::Es, true);
        let ctx = format!("Spanish {width:.0}pt");
        assert_no_header_overlap(&d, &ctx);

        let visible_top: Vec<String> = MENUS.iter().map(|m| format!("menu.{m}")).filter(|id| d.has(id)).collect();
        let has_overflow = d.has("menu.overflow");
        if visible_top.len() < MENUS.len() {
            assert!(has_overflow, "{ctx}: missing menu.overflow while only {}/{} menus are shown", visible_top.len(), MENUS.len());
            // Open overflow and confirm every hidden top-level menu is inside it.
            d.click("menu.overflow");
            for top in MENUS {
                let id = format!("menu.{top}");
                assert!(d.has(&id), "{ctx}: {id} not reachable even with overflow open");
            }
            // Verify invoking a command from an overflowed menu still works.
            d.click("menu.Help");
            assert!(!d.harness.state().auto.query("menu.help.").is_empty(), "{ctx}: Help submenu inside overflow has no entries");
        }
    }
}

#[test]
fn very_narrow_window_never_overlaps_even_at_650pt() {
    let mut d = Driver::open_with(650.0, Language::Es, true);
    assert_no_header_overlap(&d, "Spanish 650pt");
    assert!(d.has("menu.overflow"), "Spanish 650pt: expected overflow menu");
    d.click("menu.overflow");
    for top in MENUS {
        let id = format!("menu.{top}");
        assert!(d.has(&id), "Spanish 650pt: {id} missing from overflow");
    }
}

#[test]
fn high_zoom_360pt_header_keeps_overflow_button_reachable() {
    // 900 pt window at 250% UI scale -> 360 pt logical header width.
    let mut d = Driver::open_with(360.0, Language::Es, true);
    assert_no_header_overlap(&d, "Spanish 360pt");
    assert!(d.has("menu.overflow"), "Spanish 360pt: expected overflow menu");
    let overflow = d.harness.state().auto.query("menu.overflow");
    assert!(overflow[0].rect[2] >= 8.0, "Spanish 360pt: overflow button has unusable width: {:?}", overflow[0].rect);
    assert!(overflow[0].rect[0] + overflow[0].rect[2] <= 360.0, "Spanish 360pt: overflow button outside window");
    d.click("menu.overflow");
    for top in MENUS {
        let id = format!("menu.{top}");
        assert!(d.has(&id), "Spanish 360pt: {id} not reachable from overflow");
    }
}

#[test]
fn wide_window_shows_all_menus_without_overflow() {
    for lang in [Language::En, Language::Es] {
        let mut d = Driver::open_with(1600.0, lang, true);
        let ctx = format!("{lang:?} 1600pt");
        assert_no_header_overlap(&d, &ctx);
        for top in MENUS {
            assert!(d.has(&format!("menu.{top}")), "{ctx}: missing top-level menu.{top}");
        }
        assert!(!d.has("menu.overflow"), "{ctx}: unexpected overflow button on wide window");
        assert!(d.has("header.workspaceName"), "{ctx}: workspace name should be visible on wide window");
        assert!(d.has("header.discord"), "{ctx}: Discord button should be visible on wide window");
        // Discord should be the full labelled pill (> 60 pt wide).
        let discord = d.harness.state().auto.query("header.discord");
        assert!(discord[0].rect[2] > 60.0, "{ctx}: expected full Discord pill, got width {}", discord[0].rect[2]);
    }
}

#[test]
fn macos_without_in_window_menu_bar_keeps_right_cluster() {
    let mut d = Driver::open_with(1100.0, Language::Es, false);
    assert!(d.harness.state().auto.query("menu.").is_empty(), "no in-window menus when show_menu_bar is false");
    assert!(d.has("header.workspaceName"), "workspace name stays when menus are native");
    assert!(d.has("header.discord"), "Discord pill stays when menus are native");
    let discord = d.harness.state().auto.query("header.discord");
    assert!(discord[0].rect[2] > 60.0, "expected full Discord pill without in-window menus");
}

#[test]
fn workspace_popup_still_opens_when_workspace_name_is_hidden() {
    let mut d = Driver::open_with(940.0, Language::Es, true);
    assert!(d.has("header.workspaces"), "Workspaces icon button must stay clickable");
    d.click("header.workspaces");
    assert!(d.has("header.workspaces.reset"), "Workspaces popup should open from the icon button");
    let _ = d.ok("ui.key", json!({"key": "Escape"}));
}
