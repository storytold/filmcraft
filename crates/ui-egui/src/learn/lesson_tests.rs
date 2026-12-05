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

const HEAD: &str = "id='x'
session='basic'
order=1
title='x'
[[step]]
text='t'
";

fn parse_done(done: &str) -> Result<super::Done, String> {
    super::lesson::parse(
        "x",
        &format!(
            "{HEAD}done={done}
"
        ),
    )
    .map(|mut l| l.steps.remove(0).done)
}

/// A completion table with two kinds is refused rather than silently keeping one.
#[test]
fn ambiguous_completion_is_refused() {
    let e = parse_done("{tool='razor', workspace='Color'}").unwrap_err();
    assert!(e.contains("more than one kind"), "{e}");
}

/// A misspelt key in a completion table is named in the error, not hidden behind a generic one.
#[test]
fn unknown_completion_field_is_named() {
    let e = parse_done("{tool='razor', tolo='x'}").unwrap_err();
    assert!(e.contains("tolo"), "{e}");
    let e = parse_done("{any=[{panel_visibel='Timeline'}]}").unwrap_err();
    assert!(e.contains("panel_visibel"), "{e}");
}

#[test]
fn playhead_in_range_parses_and_rejects_reversed_ranges() {
    let Ok(super::Done::PlayheadInRange { from, to }) = parse_done("{playhead_in_range=[1, 2.5]}") else { panic!("not a playhead range") };
    assert!(from < to);
    let e = parse_done("{playhead_in_range=[3, 1]}").unwrap_err();
    assert!(e.contains("playhead_in_range"), "{e}");
}

/// Tool, panel and workspace names are checked against the app's own lists when lessons load.
#[test]
fn unknown_names_are_refused_at_load() {
    let good = format!(
        "{HEAD}done={{tool='razor'}}
"
    );
    assert!(super::lesson::load(&[("good", &good)]).is_ok());
    for (bad, name) in [
        ("done={tool='lazer'}", "lazer"),
        ("done={workspace='Colour'}", "Colour"),
        ("done={any=[{panel_visible='Timelime'}, 'next']}", "Timelime"),
        (
            "reveal={panel='Effect Control'}
done='next'",
            "Effect Control",
        ),
        (
            "reveal={workspace='Edit'}
done='next'",
            "Edit",
        ),
    ] {
        let src = format!(
            "{HEAD}{bad}
"
        );
        let e = super::lesson::load(&[("bad", &src)]).unwrap_err();
        assert!(e.contains(name), "{bad}: {e}");
    }
}

#[test]
fn two_lessons_in_one_place_are_refused() {
    let a = format!(
        "{HEAD}done='next'
"
    );
    let b = a.replace("id='x'", "id='y'");
    let e = super::lesson::load(&[("a", &a), ("b", &b)]).unwrap_err();
    assert!(e.contains("share session and order"), "{e}");
    let c = b.replace("order=1", "order=2");
    assert!(super::lesson::load(&[("a", &a), ("c", &c)]).is_ok());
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
        for step in &lesson.steps {
            let Some(target) = step.target.as_deref() else { continue };
            // a panel behind another tab registers only once the step's reveal shows it; the
            // lesson drivers check that it is found then
            let revealed = matches!(&step.reveal, Some(super::Reveal::Panel(p)) if crate::dock::PanelKind::from_name(p).is_some_and(|k| target == format!("panel.{}", k.id())));
            assert!(revealed || ids.iter().any(|id| super::lesson::target_matches(target, id)), "{}: unknown target `{target}`", lesson.id);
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
