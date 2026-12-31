//! The Timeline overview: part of the Quick Edit workspace only, on by default there and turned
//! off from the wrench menu, its press and drag recentring the view without an undo step.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use serde_json::json;

driver! {
    Driver;
    fn after_ok(&mut self) {
        self.frames(2);
    }
}

impl Driver {
    fn launch(data: &std::path::Path) -> Self {
        let mut session = demo_session();
        session.prefs_path = Some(data.join("preferences.json"));
        Self::open(session, builder())
    }
}

fn undo_len(d: &mut Driver) -> usize {
    d.exec("history.list", json!({}))["undo"].as_array().expect("undo list").len()
}

#[test]
fn the_overview_shows_in_quick_edit_only_and_recentres_the_view_without_undo() {
    let mut d = Driver::demo();
    assert_eq!(d.app().ui.workspace, "Editing");
    assert!(!d.has("timeline.overview"), "the other workspaces keep the time area to themselves");
    d.click("timeline.toggle.settings");
    assert!(d.has("timeline.settings.showThumbnails"), "the wrench menu opened");
    assert!(!d.has("timeline.settings.showOverview"), "outside Quick Edit the overview has no option");
    d.click("timeline.toggle.settings");

    d.ok("ui.menu.invoke", json!({"id": "window.workspace.quickedit"}));
    d.frames(3);
    assert_eq!(d.app().ui.workspace, "Quick Edit");
    assert!(d.has("timeline.overview"), "Quick Edit opens with the overview on by default");

    let band = d.expect_rect("timeline.overview");
    let ruler = d.expect_rect("timeline.ruler");
    assert!((band[0] - ruler[0]).abs() < 2.0, "the overview starts where the ruler does, after the headers: band {band:?}, ruler {ruler:?}");
    assert!((band[2] - ruler[2]).abs() < 2.0, "the overview spans the ruler's width: band {band:?}, ruler {ruler:?}");
    assert!(((band[1] + band[3]) - ruler[1]).abs() < 2.0, "the overview sits directly above the ruler: band {band:?}, ruler {ruler:?}");

    let x = |share: f64| band[0] + band[2] * share;
    let y = band[1] + band[3] / 2.0;
    let undo = undo_len(&mut d);
    let first = d.app().ui.timeline.time.start;
    d.ok("ui.click", json!({"x": x(0.85), "y": y}));
    d.frames(3);
    let clicked = d.app().ui.timeline.time.start;
    assert!(clicked > first, "a click to the right moves the view later: {first:?} -> {clicked:?}");
    d.ok("ui.drag", json!({"from": {"x": x(0.85), "y": y}, "to": {"x": x(0.15), "y": y}, "steps": 6}));
    d.frames(3);
    let dragged = d.app().ui.timeline.time.start;
    assert!(dragged < clicked, "dragging to the left moves the view back: {clicked:?} -> {dragged:?}");
    assert_eq!(undo_len(&mut d), undo, "moving the overview changes no document state, so no undo step");

    d.ok("ui.menu.invoke", json!({"id": "window.workspace.vertical"}));
    d.frames(3);
    assert_eq!(d.app().ui.workspace, "Vertical");
    assert!(d.app().ui.timeline.show_overview, "the Quick Edit setting is left as it was");
    assert!(!d.has("timeline.overview"), "no overview in another workspace");
}

#[test]
fn the_wrench_option_turns_the_overview_off_in_quick_edit_and_remembers_it() {
    let data = std::env::temp_dir().join(format!("filmcraft-overview-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();

    let mut d = Driver::launch(&data);
    d.ok("ui.menu.invoke", json!({"id": "window.workspace.quickedit"}));
    d.frames(3);
    assert!(d.has("timeline.overview"), "the overview is on by default in Quick Edit");
    d.click("timeline.toggle.settings");
    assert!(d.has("timeline.settings.showOverview"), "Quick Edit's wrench menu offers the overview");
    d.ok("ui.click", json!({"id": "timeline.settings.showOverview"}));
    d.frames(3);
    assert!(!d.app().ui.timeline.show_overview, "the checkbox turns it off");
    assert!(!d.has("timeline.overview"), "the band goes with it");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(data.join("timeline.json")).expect("timeline.json")).unwrap()["showOverview"],
        json!(false)
    );
    drop(d);

    let mut d = Driver::launch(&data);
    assert_eq!(d.app().ui.workspace, "Quick Edit", "the workspace in use comes back");
    assert!(!d.app().ui.timeline.show_overview, "the overview stays off across a restart");
    assert!(!d.has("timeline.overview"));
    d.click("timeline.toggle.settings");
    d.ok("ui.click", json!({"id": "timeline.settings.showOverview"}));
    d.frames(3);
    assert!(d.has("timeline.overview"), "the wrench option turns it back on");
    let _ = std::fs::remove_dir_all(&data);
}
