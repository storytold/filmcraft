//! The fallback graphics notice (#820): shown while the desktop app runs in a fallback graphics
//! mode, its button saves the default mode for the next start, and it can be closed.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, driver, start};
use filmcraft_engine::Session;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::graphics_notice::GraphicsNotice;
use serde_json::json;

driver!(Driver);

impl Driver {
    fn new(notice: Option<GraphicsNotice>) -> Self {
        let (tx, rx) = channel();
        let mut app = FilmcraftApp::new(Session::default(), &egui::Context::default()).with_control(rx);
        app.graphics_notice = notice;
        let harness = build(builder(), app);
        start(Driver { harness, tx })
    }
    fn ids(&mut self) -> Vec<String> {
        let v = self.call("ui.elements", json!({"prefix": "graphics.notice"}));
        assert_eq!(v["ok"], json!(true), "{v}");
        v["result"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap().to_string()).collect()
    }

    /// The accessible name of element `id`.
    fn label(&mut self, id: &str) -> String {
        let v = self.call("ui.elements", json!({"prefix": id}));
        assert_eq!(v["ok"], json!(true), "{v}");
        v["result"].as_array().unwrap().iter().find(|e| e["id"] == json!(id)).and_then(|e| e["label"].as_str()).unwrap_or_default().to_string()
    }

    fn click(&mut self, id: &str) {
        let v = self.call("ui.click", json!({"id": id}));
        assert_eq!(v["ok"], json!(true), "{id}: {v}");
        self.frames(3);
    }
}

#[test]
fn no_notice_in_the_default_graphics_mode() {
    let mut d = Driver::new(None);
    assert!(d.ids().is_empty(), "{:?}", d.ids());
}

#[test]
fn the_reset_button_saves_the_default_mode_once_and_close_hides_the_notice() {
    let resets = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&resets);
    let notice = GraphicsNotice::new(
        "software rendering".to_string(),
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    );
    let mut d = Driver::new(Some(notice));
    let ids = d.ids();
    for id in ["graphics.notice", "graphics.notice.reset", "graphics.notice.close"] {
        assert!(ids.iter().any(|i| i == id), "{id} in {ids:?}");
    }
    assert!(d.app().graphics_notice.as_ref().is_some_and(|n| !n.reset_done));
    d.click("graphics.notice.reset");
    assert_eq!(resets.load(Ordering::SeqCst), 1);
    assert!(d.app().graphics_notice.as_ref().is_some_and(|n| n.reset_done));
    // done: the button is gone, the notice says when it takes effect
    let ids = d.ids();
    assert!(!ids.iter().any(|i| i == "graphics.notice.reset"), "{ids:?}");
    assert!(ids.iter().any(|i| i == "graphics.notice"));
    {
        // The card shows its message as a text of its own under the title.
        use egui_kittest::kittest::{By, Queryable as _};
        let message = "The default graphics are used from the next start.";
        assert!(d.harness.query_all(By::new().predicate(|a| a.value().as_deref() == Some(message))).next().is_some(), "the notice shows: {message}");
    }

    d.click("graphics.notice.close");
    assert!(d.ids().is_empty());
    assert_eq!(resets.load(Ordering::SeqCst), 1);
}

/// The card is already up when the interface language changes; its title, with the mode's name,
/// and its button then read in the new language.
#[test]
fn the_notice_follows_the_interface_language() {
    use filmcraft_ui_egui::i18n::{I18N, code_lang, fmt};
    let notice = GraphicsNotice::new("software rendering".to_string(), Arc::new(|| Ok(())));
    let mut d = Driver::new(Some(notice));
    let english = d.label("graphics.notice.reset");
    assert!(!english.is_empty(), "the card is posted before the change");
    let es = code_lang("es").unwrap_or_else(|| panic!("es is offered"));
    let title = fmt(I18N.t(es, "Safe graphics mode: {mode}"), &[("mode", I18N.t(es, "software rendering"))]);
    let reset = I18N.t(es, "Use Default Graphics");
    assert_ne!(reset, english, "the premise: the button's word is translated");
    d.exec("prefs.set", json!({"key": "general.interfaceLanguage", "value": "es"}));
    d.frames(3);
    assert!(d.label("graphics.notice").contains(&title), "{:?} shows {title:?}", d.label("graphics.notice"));
    assert_eq!(d.label("graphics.notice.reset"), reset);
    assert_eq!(d.ids().iter().filter(|id| *id == "graphics.notice").count(), 1, "one card, not a second one beside the first");
}

#[test]
fn a_reset_that_cannot_be_saved_says_why_and_keeps_the_button() {
    let notice = GraphicsNotice::new("DirectX 12 only".to_string(), Arc::new(|| Err("can't write graphics-start.json: read-only".into())));
    let mut d = Driver::new(Some(notice));
    d.click("graphics.notice.reset");
    assert!(d.app().ui.status.contains("read-only"), "{}", d.app().ui.status);
    assert!(d.app().graphics_notice.as_ref().is_some_and(|n| !n.reset_done));
    assert!(d.ids().iter().any(|i| i == "graphics.notice.reset"));
}

/// Three newer sticky cards drop the notice's card for the window's card limit: that is no close, so Use Default
/// Graphics comes back once a card leaves, and the repost drops none of the others.
#[test]
fn a_dropped_notice_comes_back_when_there_is_room() {
    use craft::ui::runtime::env::WindowKey;
    use craft::ui::runtime::toast::{self, Toast};
    let notice = GraphicsNotice::new("software rendering".to_string(), Arc::new(|| Ok(())));
    let mut d = Driver::new(Some(notice));
    assert!(d.ids().iter().any(|i| i == "graphics.notice.reset"));
    let ctx = d.harness.ctx.clone();
    let others: Vec<_> = (0..3).map(|n| toast::post(&ctx, &WindowKey::main(), Toast::new(format!("other {n}")).timeout(None))).collect();
    d.frames(3);
    assert!(!d.ids().iter().any(|i| i == "graphics.notice.reset"), "the limit dropped the card");
    assert!(d.app().graphics_notice.as_ref().is_some_and(|n| !n.closed), "a drop is no close");
    assert_eq!(toast::cards(&ctx, &WindowKey::main()).len(), 3, "no repost while the window is full");
    toast::dismiss(&ctx, others[0]);
    d.frames(3);
    assert!(d.ids().iter().any(|i| i == "graphics.notice.reset"), "the action is offered again");
    let ids: Vec<_> = toast::cards(&ctx, &WindowKey::main()).into_iter().map(|card| card.id).collect();
    assert!(others[1..].iter().all(|id| ids.contains(id)), "the repost dropped no other card");
}
