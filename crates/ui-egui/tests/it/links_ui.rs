//! Headless UI test of the community links: Help menu commands, the header Discord button, the
//! About dialog and the Home (Import) screen.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `links-*.png` there; without it no GPU is needed.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use filmcraft_ui_egui::links;
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }
    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 2, &format!("links-{name}.png"));
    }
}

#[test]
fn community_links_everywhere() {
    let mut d = Driver::demo();
    // Help menu: every link is a command that reports the URL it opened.
    for (id, _, url) in links::ALL {
        let r = d.ok("engine.execute", json!({"command": id, "params": {}}));
        assert_eq!(r["url"], json!(url), "{id}");
    }
    // Help menu rows (the menu model): each link row says the address it opens.
    let menu = d.ok("ui.menu.list", json!({}));
    let rows = menu.as_array().expect("the menu rows");
    for (id, _, url) in links::ALL {
        let row = rows.iter().find(|row| row["id"] == id).unwrap_or_else(|| panic!("Help menu lists {id}"));
        assert_eq!(row["tooltip"], json!(url), "{id}'s row says its own address");
    }
    // The header shows the Discord button by default.
    assert_eq!(d.ids("header.discord"), vec!["header.discord".to_string()]);
    d.snapshot("header");
    // About dialog (the framework's): the Discord button, then website, app page, GitHub, issues,
    // read from its access tree by their visible labels.
    d.ok("engine.execute", json!({"command": "app.about", "params": {}}));
    d.frames(3);
    {
        use egui_kittest::kittest::Queryable as _;
        for (label, url) in [
            ("Join the ArtCraft Discord", links::DISCORD),
            ("getartcraft.com", links::WEBSITE),
            ("FilmCraft on getartcraft.com", links::APP_PAGE),
            ("Source code on GitHub", links::GITHUB),
            ("Report an issue", links::ISSUES),
        ] {
            d.harness.query_by_label(label).unwrap_or_else(|| panic!("About lists {label}")).click();
            crate::support::step(&mut d.harness, |_| {});
            let output = craft::ui::runtime::frame::take_output(&d.harness.ctx);
            assert!(
                output.opened.iter().any(|request| matches!(request, craft::ui::runtime::open::OpenRequest::Url { url: target, .. } if target == url)),
                "{label} opens {url}"
            );
        }
    }
    d.snapshot("about");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(d.harness.state().dialog.is_none(), "Escape closes About");
    // Home: community links.
    d.ok("engine.execute", json!({"command": "mode.home", "params": {}}));
    d.frames(3);
    let home = d.ids("home.link.");
    for id in ["home.link.discord", "home.link.website", "home.link.appPage", "home.link.github"] {
        assert!(home.iter().any(|a| a == id), "{id} in {home:?}");
    }
    d.snapshot("home");
}

#[test]
fn system_info_copies_a_report_for_bug_filing() {
    use egui_kittest::kittest::Queryable as _;
    let mut d = Driver::demo();
    let menu = d.ok("ui.menu.list", json!({}));
    assert!(menu.as_array().unwrap().iter().any(|row| row["id"] == "help.systemInfo"));
    let response = d.ok("engine.execute", json!({"command": "help.systemInfo", "params": {}}));
    assert_eq!(response["dialog"], "systemInfo");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while d.ids("systemInfo.copy").is_empty() {
        assert!(std::time::Instant::now() < deadline, "the system report never became ready");
        std::thread::yield_now();
        d.frames(1);
    }
    let copy = d.harness.query_by_label("Copy").expect("the Copy button is visible");
    copy.click();
    d.frames(3);
    let copied = craft::ui::runtime::commands::ClipboardHandle::of(&d.harness.ctx).read_text().unwrap().unwrap();
    // The report opens with the build it describes, and states the architecture it was built for.
    assert!(copied.lines().next().is_some_and(|header| header.contains(filmcraft_ui_egui::os_window::display_version())), "{copied}");
    assert!(copied.contains(std::env::consts::ARCH));
    // One fact per line, and the report says what it is: never a bare value.
    assert!(copied.lines().count() >= 4 && copied.lines().skip(1).all(|line| line.contains(": ")), "{copied}");
    // The command's report and the dialog's copy are one report, and says each fact once.
    assert_eq!(copied, response["report"].as_str().expect("the command answers with the report"));
    // On desktop the worker's snapshot is in it: the system's own name for itself, which the build's constants lack.
    if let Some(system) = craft::platform::diagnostics::collect(Default::default()) {
        let named = copied.lines().filter(|line| line.split_once(": ").is_some_and(|(_, value)| value == system.os)).count();
        assert_eq!(named, 1, "the system's name is one line of the report: {copied}");
    }
    let labels: Vec<&str> = copied.lines().skip(1).filter_map(|line| line.split_once(": ").map(|(label, _)| label)).collect();
    let unique: std::collections::BTreeSet<&str> = labels.iter().copied().collect();
    assert_eq!(labels.len(), unique.len(), "no fact is listed twice: {copied}");
}
