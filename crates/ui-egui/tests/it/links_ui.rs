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
    let text = menu.to_string();
    for (id, _, url) in links::ALL {
        assert!(text.contains(id) && text.contains(url), "Help menu lists {id} with {url}");
    }
    // Header: the Discord button is always there.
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
    let after_about = d.ids("").len();
    let about_open = d.harness.state().dialog;
    // Home screen (Import mode): community links.
    d.ok("engine.execute", json!({"command": "mode.import", "params": {}}));
    d.frames(3);
    let home = d.ids("import.link.");
    if home.is_empty() {
        let shown = d.ids("import.");
        let all = d.ids("");
        let first: Vec<&String> = all.iter().take(40).collect();
        let dialogs = d.ok("ui.inspect", json!({}))["dialogs"].clone();
        let mode = format!("{:?}", d.harness.state().ui.mode);
        eprintln!(
            "DIAG community_links_everywhere: mode {mode}; import.* {shown:?}; dialogs {dialogs}; {} ids, first {first:?}; after About {after_about} ids, app dialog {about_open:?}",
            all.len()
        );
    }
    for id in ["import.link.discord", "import.link.website", "import.link.appPage", "import.link.github"] {
        assert!(home.iter().any(|a| a == id), "{id} in {home:?}");
    }
    d.snapshot("home");
}
