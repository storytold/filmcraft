use std::collections::BTreeSet;

use egui_kittest::Harness;
use serde_json::json;

use super::{LESSONS, load_all};
use crate::FilmcraftApp;

#[test]
fn all_bundled_lessons_parse() {
    let lessons = load_all().unwrap();
    assert_eq!(lessons.len(), LESSONS.len());
    assert!(lessons.iter().all(|l| !l.steps.is_empty()), "every lesson has steps");
    assert!(lessons.windows(2).all(|w| (w[0].session, w[0].order) <= (w[1].session, w[1].order)), "sorted by (session, order)");
}

#[test]
fn lesson_ids_unique() {
    let lessons = load_all().unwrap();
    let ids: BTreeSet<_> = lessons.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(ids.len(), lessons.len(), "duplicate lesson id");
}

/// A completion table with two kinds is refused rather than silently keeping one.
#[test]
fn ambiguous_completion_is_refused() {
    let src = "id='x'\nsession='basic'\norder=1\ntitle='x'\n[[step]]\ntext='t'\ndone={tool='razor', workspace='Color'}\n";
    assert!(super::lesson::parse("x", src).is_err());
}

/// `*` in a target matches any run of characters (dynamic ids such as `timeline.clip.V1.*`).
fn matches(pattern: &str, id: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == id,
        Some((head, rest)) => {
            id.strip_prefix(head).is_some_and(|tail| (0..=tail.len()).filter(|&i| tail.is_char_boundary(i)).any(|i| matches(rest, &tail[i..])))
        }
    }
}

/// Every automation id one frame registers in each workspace with the demo project open.
fn registered_ids() -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for workspace in crate::dock::WORKSPACES {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let mut app = FilmcraftApp::new(session);
        app.set_workspace(workspace);
        let mut h = Harness::builder().with_size(egui::vec2(1600.0, 980.0)).build_eframe(move |cc| {
            crate::framework::install_headless(&cc.egui_ctx);
            app
        });
        h.run_steps(4);
        ids.extend(h.state().auto.all().iter().map(|e| e.id.clone()));
    }
    ids
}

#[test]
fn every_target_is_a_known_automation_id() {
    let ids = registered_ids();
    for lesson in load_all().unwrap() {
        for target in lesson.steps.iter().filter_map(|s| s.target.as_deref()) {
            assert!(ids.iter().any(|id| matches(target, id)), "{}: unknown target `{target}`", lesson.id);
        }
    }
}

#[test]
fn every_command_in_done_exists() {
    let ui = crate::menus::UI_COMMANDS.iter().chain(crate::panels::keyboard::COMMANDS);
    let ui: BTreeSet<_> = ui.map(|c| c.id).collect();
    for lesson in load_all().unwrap() {
        for id in lesson.steps.iter().flat_map(|s| s.done.commands()) {
            assert!(filmcraft_engine::commands::find(id).is_some() || ui.contains(id), "{}: unknown command `{id}`", lesson.id);
        }
    }
}
