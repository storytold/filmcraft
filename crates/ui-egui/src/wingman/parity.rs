use super::*;
use std::collections::BTreeSet;

#[test]
fn ribbon_opens_chat_and_regains_focus_after_close() {
    use egui_kittest::{Harness, kittest::Queryable};

    let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
    app.session.prefs.general.show_wingman_pane = true;
    let mut h = Harness::builder().with_size(egui::vec2(1400., 900.)).build_eframe(move |cc| {
        crate::framework::install_headless(&cc.egui_ctx);
        app
    });
    h.run_steps(4);
    h.get_by_label("Wingman").click();
    h.run_steps(4);
    assert!(h.state().wingman.open);
    h.get_by_label("Close Wingman").click();
    h.run_steps(4);
    assert!(!h.state().wingman.open);
    assert!(h.get_by_label("Wingman").is_focused());
}

#[test]
fn command_index_matches_the_advertised_host_contract() {
    let host = FilmcraftApp::new(filmcraft_engine::Session::default());
    let tools = host.tools();
    let names: BTreeSet<_> = tools.iter().map(Tool::name).collect();
    assert_eq!(tools.len(), names.len(), "duplicate Wingman tool");
    let index = include_str!("../../../../docs/wingman-commands.md");
    let documented: BTreeSet<_> = index.lines().filter_map(|line| line.strip_prefix("| `")?.split_once("` |").map(|(name, _)| name)).collect();
    assert_eq!(names, documented, "update the command index with the editor contract");
    for (name, writes) in [("sequence_info", false), ("edit_film_command", true)] {
        assert_eq!(tools.iter().find(|tool| tool.name() == name).map(Tool::writes), Some(writes), "{name} access");
    }
}
