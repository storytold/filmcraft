//! An engine toast (#2443) reaches the status bar, for a message and for an error.

use egui_kittest::Harness;
use filmcraft_engine::Session;
use filmcraft_ui_egui::FilmcraftApp;

fn harness() -> Harness<'static, FilmcraftApp> {
    let app = FilmcraftApp::new(Session::default(), &egui::Context::default());
    let mut harness = crate::support::harness().with_size(egui::vec2(1200.0, 800.0)).with_max_steps(10_000).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app
    });
    for _ in 0..3 {
        harness.step();
    }
    harness
}

#[test]
fn engine_toasts_show_in_the_status_bar() {
    let mut h = harness();
    h.state_mut().session.toast("Saved the thing");
    for _ in 0..2 {
        h.step();
    }
    assert_eq!(h.state().ui.status, "Saved the thing");
    h.state_mut().session.error_toast("test", "It failed");
    for _ in 0..2 {
        h.step();
    }
    assert_eq!(h.state().ui.status, "It failed");
}

#[test]
fn an_external_error_can_be_shown_with_limited_test_fonts() {
    let mut h = harness();
    crate::support::allow_host_error_text(&h.ctx);
    // U+D30C is a Hangul syllable outside the test harness's bundled font.
    let message = "Unable to open the project (\u{D30C}).";
    h.state_mut().session.error_toast("test", message);
    for _ in 0..2 {
        h.step();
    }
    assert_eq!(h.state().ui.status, message);
    assert!(crate::support::painted_texts(&h).iter().any(|shape| shape.galley.text().contains(message)));
}
