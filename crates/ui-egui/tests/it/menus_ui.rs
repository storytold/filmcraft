//! Headless UI tests of the M3.11 menu long tail: Find, Create Search Bin (and its Project panel
//! rows), Project Settings, Scene Edit Detection, Simplify Sequence, Automate to Sequence,
//! Normalize Mix Track, Dynamic Audio Waveforms, Reveal Log Files and the System Compatibility
//! Report, and Clip ▸ Source Settings… for camera raw footage, all driven by automation id through
//! the control channel.

use std::sync::mpsc::channel;
use std::{cell::RefCell, rc::Rc};

use crate::support::{Drive, Launch, build, builder, demo_session, disclosure_click, driver, reveal_in_effect_controls, start};
use egui::accesskit::{Live, Role};
use egui_kittest::kittest::{NodeT, Queryable};
use filmcraft_engine::autosave::Preferences;
use filmcraft_engine::project::ItemId;
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::{Value, json};

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn new() -> Self {
        let s = demo_session();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(s, &egui::Context::default()).with_control(rx);
        let harness = build(builder(), app);
        start(Driver { harness, tx })
    }

    fn with_step_dt(step_dt: f32) -> Self {
        let s = demo_session();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(s, &egui::Context::default()).with_control(rx);
        let harness = build(builder().with_step_dt(step_dt), app);
        start(Driver { harness, tx })
    }

    fn item_named(&mut self, name: &str) -> u64 {
        self.app().session.project.items.values().find(|i| i.name == name).unwrap().id.0
    }

    fn dialog_open(&mut self) -> bool {
        !self.dialogs().as_array().unwrap().is_empty()
    }

    fn dialogs(&mut self) -> Value {
        self.ok("ui.inspect", json!({}))["dialogs"].clone()
    }

    /// The open Source Settings form's values.
    fn source_settings(&mut self) -> Value {
        let dialogs = self.dialogs();
        dialogs.as_array().unwrap().iter().find(|dialog| dialog["key"] == "sourceSettings").expect("Source Settings is open")["fields"].clone()
    }

    /// The live region can carry several announcements in one Status node.
    fn polite_announcements(&self, text: &str) -> usize {
        use egui::accesskit::{Live, Role};
        use egui_kittest::kittest::{NodeT, Queryable};

        self.harness
            .query_all_by_label_contains(text)
            .map(|entry| {
                let node = entry.accesskit_node();
                if node.role() == Role::Status && node.live() == Live::Polite { node.label().unwrap_or_default().matches(text).count() } else { 0 }
            })
            .sum()
    }
}

#[test]
fn native_menu_gate_follows_text_focus() {
    use craft::keymap::{Key, Mods};
    use craft::menu::{Backend, Chord, CommandRef, Dispatch, Event, MenuBar, NativeMenu};

    #[derive(Default)]
    struct Fake {
        dispatch: Rc<RefCell<Option<Dispatch>>>,
        events: Rc<RefCell<Vec<Event>>>,
    }
    impl Backend for Fake {
        fn sync(&mut self, _bar: &MenuBar) {}
        fn drain(&mut self) -> Vec<Event> {
            std::mem::take(&mut *self.events.borrow_mut())
        }
        fn attach(&mut self, dispatch: Dispatch) {
            *self.dispatch.borrow_mut() = Some(dispatch);
        }
    }

    let mut d = Driver::with_step_dt(1.0 / 60.0);
    let fake = Fake::default();
    let dispatch = fake.dispatch.clone();
    let events = fake.events.clone();
    d.app().native_menu = Some(NativeMenu::new(Box::new(fake)));
    d.exec("markers.markIn", json!({"seconds": 1.0}));
    let history = |d: &mut Driver| d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    let before = history(&mut d);
    assert!(before > 0);
    d.frames(2);

    let choose_undo = || {
        let chord = Chord::new(Mods::CMD, Key::Z);
        dispatch.borrow().as_ref().unwrap().chosen(&CommandRef::new("edit.undo"), Some(&chord), false, false, Mods::default(), None)
    };
    assert!(matches!(choose_undo(), Event::Click(_)));
    d.click("project.search");
    d.ok("ui.type", json!({"text": "abc"}));
    d.frames(2);
    assert!(matches!(choose_undo(), Event::Tap(_)), "Undo goes to the focused text field");
    assert_eq!(history(&mut d), before, "focusing a field leaves project history alone");

    // an empty spot low in the track area, away from the clips
    let [x, y, width, height] = d.element("timeline.tracks").expect("Timeline tracks");
    d.ok("ui.click", json!({"x": x + width * 0.95, "y": y + height * 0.95}));
    d.frames(2);
    let event = choose_undo();
    assert!(matches!(event, Event::Click(_)));
    events.borrow_mut().push(event);
    d.frames(2);
    assert_eq!(history(&mut d), before - 1, "Undo reaches the project without text focus");

    let before_marks = (d.app().session.active_sequence().unwrap().mark_in, d.app().session.active_sequence().unwrap().mark_out);
    d.exec("markers.markIn", json!({"seconds": 1.0}));
    d.exec("markers.markOut", json!({"seconds": 2.0}));
    for _ in 0..2 {
        let event = choose_undo();
        assert!(matches!(event, Event::Click(_)), "native Undo remains an app command with Timeline focus");
        events.borrow_mut().push(event);
    }
    d.frames(2);
    assert_eq!(
        (d.app().session.active_sequence().unwrap().mark_in, d.app().session.active_sequence().unwrap().mark_out),
        before_marks,
        "two queued native Undos restore both Timeline edits"
    );
    assert_eq!(d.polite_announcements("Undo 2 times"), 1, "queued native Undos produce one counted polite announcement");

    d.frames(30);
    let prior_marks = (d.app().session.active_sequence().unwrap().mark_in, d.app().session.active_sequence().unwrap().mark_out);
    d.exec("markers.markIn", json!({"seconds": 3.0}));
    d.exec("markers.markOut", json!({"seconds": 4.0}));
    let edited_marks = (d.app().session.active_sequence().unwrap().mark_in, d.app().session.active_sequence().unwrap().mark_out);
    assert_ne!(edited_marks.0, prior_marks.0, "the fixture changes Mark In");
    assert_ne!(edited_marks.1, prior_marks.1, "the fixture changes Mark Out");
    let undo_chord = Chord::new(Mods::CMD, Key::Z);
    let undo_event = dispatch.borrow().as_ref().unwrap().chosen(&CommandRef::new("edit.undo"), Some(&undo_chord), false, false, Mods::default(), None);
    assert!(matches!(undo_event, Event::Click(_)), "native Undo remains an app command with Timeline focus");
    events.borrow_mut().push(undo_event);
    let (undo_request, undo_reply) = craft::automation::ControlRequest::new("ui.menu.invoke", json!({"id": "edit.undo"}));
    let (_, sender) = d.parts();
    sender.send(undo_request).unwrap();
    d.frames(1);
    let undo_response = undo_reply.try_recv().unwrap();
    assert_eq!(undo_response["ok"], true);
    assert!(undo_response["result"]["undone"].as_str().is_some(), "the ordinary menu route undoes one edit: {undo_response}");
    assert_eq!(
        (d.app().session.active_sequence().unwrap().mark_in, d.app().session.active_sequence().unwrap().mark_out),
        prior_marks,
        "the ordinary and native Undo each restore one Timeline edit"
    );
    assert_eq!(d.polite_announcements("Undo 2 times"), 1, "ordinary and native Undo in the same frame produce one counted polite announcement");
    assert_mixed_native_history_in_spanish(&mut d, &dispatch, &events);

    d.ok("ui.set", json!({"tool": "Type"}));
    d.frames(3);
    let [x, y, width, height] = d.element("program.picture").expect("Program picture");
    d.ok("ui.click", json!({"x": x + width * 0.3, "y": y + height * 0.2}));
    d.frames(3);
    assert!(d.has("program.textEdit"), "the canvas text editor is open");
    let focus = d.ok("ui.inspect", json!({}))["keyboardFocus"]["elementIds"].clone();
    assert!(focus.as_array().unwrap().iter().any(|id| id == "program.textEdit"), "the canvas text editor has focus: {focus}");
    assert!(matches!(choose_undo(), Event::Tap(_)), "Undo goes to the canvas text editor");
}

fn assert_mixed_native_history_in_spanish(d: &mut Driver, dispatch: &RefCell<Option<craft::menu::Dispatch>>, events: &RefCell<Vec<craft::menu::Event>>) {
    use craft::keymap::{Key, Mods};
    use craft::menu::{Chord, CommandRef, Event};

    d.frames(30);
    d.ok("ui.menu.invoke", json!({"id": "app.language.spanish"}));
    d.frames(2);
    assert_eq!(filmcraft_ui_egui::i18n::code(filmcraft_ui_egui::i18n::lang()), "es");

    let marks = |d: &mut Driver| {
        let seq = d.app().session.active_sequence().unwrap();
        (seq.mark_in, seq.mark_out)
    };
    let before_mixed = marks(d);
    d.exec("markers.markIn", json!({"seconds": 3.0}));
    let first_edit = marks(d);
    d.exec("markers.markOut", json!({"seconds": 4.0}));
    assert_ne!(first_edit.0, before_mixed.0, "the mixed control changes Mark In");
    assert_ne!(marks(d).1, first_edit.1, "the mixed control changes Mark Out");

    let redo_chord = Chord::new(Mods { shift: true, ..Mods::CMD }, Key::Z);
    let redo_event = dispatch.borrow().as_ref().unwrap().chosen(&CommandRef::new("edit.redo"), Some(&redo_chord), false, false, Mods::default(), None);
    assert!(matches!(redo_event, Event::Click(_)), "native Redo remains an app command with Timeline focus");
    events.borrow_mut().push(redo_event);
    let (_, sender) = d.parts();
    let undo_replies = [(), ()].map(|()| {
        let (request, reply) = craft::automation::ControlRequest::new("ui.menu.invoke", json!({"id": "edit.undo"}));
        sender.send(request).unwrap();
        reply
    });
    d.frames(1);
    for reply in undo_replies {
        let response = reply.try_recv().unwrap();
        assert_eq!(response["ok"], true);
        assert!(response["result"]["undone"].as_str().is_some());
    }
    assert_eq!(marks(d), first_edit, "two Undos and one native Redo leave only the first edit");
    d.frames(2);
    let expected = "Se completaron las acciones de deshacer y rehacer. Deshacer: 2. Rehacer: 1.";
    assert_eq!(d.polite_announcements(expected), 1, "the Spanish Status reports the two Undo and one Redo results once");
    for unexpected in ["Edición deshecha", "Edición rehecha", "Se deshicieron", "Se rehacieron", "Undo and redo completed"] {
        assert_eq!(d.polite_announcements(unexpected), 0, "the mixed batch must not also announce {unexpected:?}");
    }
    d.ok("ui.menu.invoke", json!({"id": "app.language.english"}));
}

#[test]
fn timeline_undo_and_redo_announce_only_successful_edits() {
    use egui::accesskit::Live;
    use egui::accesskit::Role;
    use egui_kittest::kittest::{NodeT, Queryable};

    let announced = |d: &Driver, text: &str| {
        d.harness.query_all_by_label_contains(text).any(|node| node.accesskit_node().role() == Role::Status && node.accesskit_node().live() == Live::Polite)
    };
    let mut d = Driver::with_step_dt(1.0 / 60.0);
    let [x, y, width, height] = d.element("timeline.tracks").expect("Timeline tracks");
    d.ok("ui.click", json!({"x": x + width * 0.95, "y": y + height * 0.95}));
    d.frames(2);
    assert_eq!(d.app().ui.mode, filmcraft_ui_egui::state::Mode::Edit);
    assert_eq!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::Timeline);
    let focus = d.harness.ctx.memory(|memory| memory.focused());

    let before_mark = d.app().session.active_sequence().unwrap().mark_in;
    d.exec("markers.markIn", json!({"seconds": 1.0}));
    let after_mark = d.app().session.active_sequence().unwrap().mark_in;
    assert_ne!(after_mark, before_mark, "the fixture creates a real Timeline edit");
    let undo = d.menu("edit.undo");
    assert!(undo["undone"].as_str().is_some(), "the menu route performs a Timeline Undo: {undo}");
    d.frames(2);
    assert!(announced(&d, "Edit undone"), "Undo announces through a polite Status node");
    assert_eq!(d.harness.ctx.memory(|memory| memory.focused()), focus, "Undo leaves Timeline focus unchanged");
    assert_eq!(d.app().session.active_sequence().unwrap().mark_in, before_mark, "Undo restores the original marker");

    let redo = d.menu("edit.redo");
    assert!(redo["redone"].as_str().is_some(), "the menu route performs a Timeline Redo: {redo}");
    d.frames(2);
    assert!(announced(&d, "Edit redone"), "Redo announces through a polite Status node");
    assert_eq!(d.harness.ctx.memory(|memory| memory.focused()), focus, "Redo leaves Timeline focus unchanged");
    assert_eq!(d.app().session.active_sequence().unwrap().mark_in, after_mark, "Redo restores the marker edit");
    d.frames(30);
    assert!(!announced(&d, "Edit undone"), "previous announcements clear before the direct engine controls");
    assert!(!announced(&d, "Edit redone"), "previous announcements clear before the direct engine controls");
    d.exec("edit.undo", json!({}));
    d.frames(2);
    assert_eq!(d.app().session.active_sequence().unwrap().mark_in, before_mark, "engine Undo remains functional");
    assert!(!announced(&d, "Edit undone"), "an explicit engine command does not announce in the UI");
    d.exec("edit.redo", json!({}));
    d.frames(2);
    assert_eq!(d.app().session.active_sequence().unwrap().mark_in, after_mark, "engine Redo remains functional");
    d.frames(30);
    assert!(!announced(&d, "Edit undone"), "direct engine Undo remains silent");
    assert!(!announced(&d, "Edit redone"), "direct engine Redo remains silent");
    assert!(
        !d.harness.query_all_by_label("Edit redone").any(|node| node.accesskit_node().role() == Role::Status),
        "the previous polite announcement has expired before the no-op control"
    );
    let no_op = d.call("ui.menu.invoke", json!({"id": "edit.redo"}));
    assert!(no_op.get("error").is_some(), "no-op Redo returns its existing error");
    d.frames(2);
    assert_eq!(d.app().ui.status, "nothing to redo", "the existing failure status remains truthful");
    assert!(!announced(&d, "Edit redone"), "a no-op is not announced as a redo");
}

#[test]
fn timeline_history_feedback_does_not_follow_a_replaced_project() {
    use egui::accesskit::Role;
    use egui_kittest::kittest::{NodeT, Queryable};

    filmcraft_ui_egui::i18n::in_english(|| {
        let mut d = Driver::with_step_dt(1.0 / 60.0);
        d.ok("ui.menu.invoke", json!({"id": "app.language.english"}));
        let [x, y, width, height] = d.element("timeline.tracks").expect("Timeline tracks");
        d.ok("ui.click", json!({"x": x + width * 0.95, "y": y + height * 0.95}));
        d.frames(2);
        assert_eq!(d.app().ui.mode, filmcraft_ui_egui::state::Mode::Edit);
        assert_eq!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::Timeline);
        d.exec("markers.markIn", json!({"seconds": 1.0}));
        let original_epoch = d.app().session.document_epoch;

        let (undo, undo_reply) = craft::automation::ControlRequest::new("ui.menu.invoke", json!({"id": "edit.undo"}));
        let (replace, replace_reply) =
            craft::automation::ControlRequest::new("engine.execute", json!({"id": "file.newProject", "params": {"name": "Replacement", "force": true}}));
        let (_, sender) = d.parts();
        sender.send(undo).unwrap();
        sender.send(replace).unwrap();
        d.frames(1);
        let undo = undo_reply.try_recv().unwrap();
        assert_eq!(undo["ok"], true);
        assert!(undo["result"]["undone"].as_str().is_some(), "the old project really was edited");
        let replaced = replace_reply.try_recv().unwrap();
        assert_eq!(replaced["ok"], true);
        assert_eq!(replaced["result"]["name"], "Replacement");
        assert_ne!(d.app().session.document_epoch, original_epoch);

        d.frames(2);
        assert!(
            !d.harness.query_all_by_label_contains("Edit undone").any(|node| node.accesskit_node().role() == Role::Status),
            "the replacement project must not announce an Undo from the previous document"
        );
    });
}

#[test]
fn timeline_batches_successful_undo_actions_from_one_ui_command_frame() {
    use filmcraft_ui_egui::i18n;

    i18n::in_english(|| {
        for (language, language_command, undo_text, redo_text, mixed_text) in [
            ("en", "app.language.english", "Undo 2 times", "Redo 2 times", "Undo and redo completed. Undo: 1. Redo: 1."),
            (
                "es",
                "app.language.spanish",
                "Se deshicieron 2 acciones",
                "Se rehacieron 2 acciones",
                "Se completaron las acciones de deshacer y rehacer. Deshacer: 1. Rehacer: 1.",
            ),
        ] {
            let mut d = Driver::with_step_dt(1.0 / 60.0);
            d.ok("ui.menu.invoke", json!({"id": language_command}));
            d.frames(2);
            assert_eq!(i18n::lang(), i18n::code_lang(language).expect("test language is offered"));
            let [x, y, width, height] = d.element("timeline.tracks").expect("Timeline tracks");
            d.ok("ui.click", json!({"x": x + width * 0.95, "y": y + height * 0.95}));
            d.frames(2);
            assert_eq!(d.app().ui.mode, filmcraft_ui_egui::state::Mode::Edit);
            assert_eq!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::Timeline);

            let marks = |d: &mut Driver| {
                let sequence = d.app().session.active_sequence().unwrap();
                (sequence.mark_in, sequence.mark_out)
            };
            let before = marks(&mut d);
            d.exec("markers.markIn", json!({"seconds": 1.0}));
            d.exec("markers.markOut", json!({"seconds": 2.0}));
            let edited = marks(&mut d);
            assert_ne!(edited.0, before.0, "the fixture changes Mark In");
            assert_ne!(edited.1, before.1, "the fixture changes Mark Out");

            for (commands, expected_marks, wanted) in [
                (["edit.undo", "edit.undo"], before, undo_text),
                (["edit.redo", "edit.redo"], edited, redo_text),
                (["edit.undo", "edit.redo"], edited, mixed_text),
            ] {
                d.frames(30);
                assert_eq!(d.polite_announcements(wanted), 0, "the exact announcement did not exist before this batch");
                let (_, sender) = d.parts();
                let replies = commands.map(|id| {
                    let (request, reply) = craft::automation::ControlRequest::new("ui.menu.invoke", json!({"id": id}));
                    sender.send(request).unwrap();
                    reply
                });
                d.frames(1);
                for (id, reply) in commands.into_iter().zip(replies) {
                    let reply = reply.try_recv().unwrap();
                    let outcome = if id == "edit.undo" { "undone" } else { "redone" };
                    assert_eq!(reply["ok"], true);
                    assert!(reply["result"][outcome].as_str().is_some(), "{id} made a change: {reply}");
                }
                assert_eq!(marks(&mut d), expected_marks, "{language}: {commands:?}");
                d.frames(2);
                assert_eq!(d.polite_announcements(wanted), 1, "{language}: {commands:?} announce {wanted:?} once");
            }
        }
    });
}

#[test]
fn bilingual_labels_follow_the_preference_on_the_live_menu_and_dock() {
    use filmcraft_ui_egui::i18n::{I18N, code_lang};
    let mut d = Driver::new();
    let german = code_lang("de").unwrap();
    let set = |d: &mut Driver, key: &str, value: Value| {
        d.exec("prefs.set", json!({"key": key, "value": value}));
        d.frames(3);
    };
    let check = |d: &mut Driver, file: &str, panel: &str| {
        let menus = d.ok("ui.menu.list", json!({}));
        let item = menus.as_array().unwrap().iter().find(|m| m["id"] == "file.mediaProperties").unwrap();
        assert_eq!(item["path"][0], file);
        let tree = d.ok("ui.accessTree", json!({}));
        assert!(tree["nodes"].as_array().unwrap().iter().any(|n| n["name"] == panel), "missing panel {panel}");
    };
    let file = I18N.t(german, "File");
    let panel = I18N.t(german, "Effect Controls");
    assert_ne!(file, "File");
    assert_ne!(panel, "Effect Controls");
    set(&mut d, "general.interfaceLanguage", json!("de"));
    check(&mut d, file, panel);
    set(&mut d, "general.showEnglishLabels", json!(true));
    check(&mut d, &format!("{file} (File)"), &format!("{panel} (Effect Controls)"));
    let menus = d.ok("ui.menu.list", json!({}));
    // Learning's command is in the keyboard table, Editing's in the menu table
    for (id, name) in [("window.workspace.editing", "Editing"), ("window.workspace.learning", "Learning"), ("edit.label.violet", "Violet")] {
        let item = menus.as_array().unwrap().iter().find(|m| m["id"] == id).unwrap();
        assert_eq!(item["label"], format!("{} ({name})", I18N.t(german, name)));
    }
    d.exec("sequence.close", json!({}));
    d.frames(3);
    let tree = d.ok("ui.accessTree", json!({}));
    let empty = "Timeline: (no sequences)";
    let expected = format!("{} ({empty})", I18N.t(german, empty));
    assert!(tree["nodes"].as_array().unwrap().iter().any(|n| n["name"] == expected), "missing {expected}");
    set(&mut d, "general.interfaceLanguage", json!("en"));
    check(&mut d, "File", "Effect Controls");
    set(&mut d, "general.showEnglishLabels", json!(false));
    set(&mut d, "general.interfaceLanguage", json!("de"));
    check(&mut d, file, panel);
}

#[test]
fn menu_items_toggles_and_help() {
    let mut d = Driver::new();
    let menus = d.ok("ui.menu.list", json!({}));
    let find = |id: &str| menus.as_array().unwrap().iter().find(|m| m["id"] == id).cloned().unwrap_or_else(|| panic!("{id} not in menus"));
    assert_eq!(find("view.dynamicAudioWaveforms")["checked"], true);
    assert_eq!(find("help.systemCompatibilityReport")["path"], json!(["Help"]));
    assert_eq!(find("file.mediaProperties")["path"], json!(["File", "Get Media File Properties for"]));
    assert_eq!(find("clip.sceneEditDetection")["label"], "Scene Edit Detection…");
    // Dynamic Audio Waveforms toggles
    d.menu("view.dynamicAudioWaveforms");
    assert!(!d.app().ui.extras.dynamic_waveforms);
    let menus = d.ok("ui.menu.list", json!({}));
    assert_eq!(menus.as_array().unwrap().iter().find(|m| m["id"] == "view.dynamicAudioWaveforms").unwrap()["checked"], false);
    // System Compatibility Report
    assert_eq!(d.menu("help.systemCompatibilityReport")["dialog"], "systemReport");
    assert!(d.has("systemReport.ok"));
    d.click("systemReport.ok");
    assert!(!d.dialog_open());
    // Reveal Log Files writes this session's log and reveals it
    let r = d.ok("ui.menu.invoke", json!({"id": "help.revealLogFiles"}));
    let path = r["path"].as_str().unwrap().to_string();
    let opened = craft::ui::runtime::frame::take_output(&d.harness.ctx).opened;
    assert!(std::fs::read_to_string(&path).unwrap().contains("\"os\""));
    assert!(opened.iter().any(|request| matches!(request, craft::ui::runtime::open::OpenRequest::Reveal(p) if p == std::path::Path::new(&path))));
    let _ = std::fs::remove_file(&path);
    // Import from Media Browser needs a Media Browser selection
    assert_eq!(d.call("ui.menu.invoke", json!({"id": "file.importFromMediaBrowser"}))["ok"], false);
}

#[test]
fn quiet_waveform_boost_is_a_separate_persisted_view_option() {
    let dir = tempfile::tempdir().unwrap();
    let prefs_path = dir.path().join("preferences.json");
    std::fs::write(&prefs_path, r#"{"timeline":{}}"#).unwrap();
    let open_with_prefs = || {
        let mut session = demo_session();
        session.prefs = Preferences::load(&prefs_path);
        session.prefs_path = Some(prefs_path.clone());
        Driver::open(session, builder())
    };
    let mut d = open_with_prefs();
    let view_item = |d: &mut Driver, id: &str| {
        let menus = d.ok("ui.menu.list", json!({}));
        menus.as_array().unwrap().iter().find(|entry| entry["id"] == id).unwrap().clone()
    };
    let boost = "view.boostQuietWaveforms";
    let dynamic = "view.dynamicAudioWaveforms";
    let menus = d.ok("ui.menu.list", json!({}));
    assert!(menus.as_array().unwrap().windows(2).any(|pair| pair[0]["id"] == dynamic && pair[1]["id"] == boost));
    let initial = view_item(&mut d, boost);
    assert_eq!(initial["path"], json!(["View"]));
    assert_eq!(initial["checked"], false);
    assert_eq!(view_item(&mut d, dynamic)["checked"], true);

    d.menu(boost);
    assert_eq!(view_item(&mut d, boost)["checked"], true);
    assert_eq!(view_item(&mut d, dynamic)["checked"], true);
    d.menu(dynamic);
    assert_eq!(view_item(&mut d, dynamic)["checked"], false);
    assert_eq!(view_item(&mut d, boost)["checked"], true);

    let mut reopened = open_with_prefs();
    assert_eq!(view_item(&mut reopened, boost)["checked"], true);
    reopened.menu(boost);
    assert_eq!(view_item(&mut reopened, boost)["checked"], false);
    assert!(!Preferences::load(&prefs_path).timeline.boost_quiet_waveforms);
}

/// #2623: the engine's on/off commands in the Sequence and Markers menus show their state, so
/// choosing one visibly turns it on or off.
#[test]
fn engine_toggles_show_their_checkmark() {
    let mut d = Driver::new();
    let checked = |d: &mut Driver, id: &str| {
        let menus = d.ok("ui.menu.list", json!({}));
        menus.as_array().unwrap().iter().find(|m| m["id"] == id).unwrap_or_else(|| panic!("{id} not in menus"))["checked"].clone()
    };
    for (id, on) in [
        ("sequence.snap", true),
        ("sequence.linkedSelection", true),
        ("sequence.selectionFollowsPlayhead", false),
        ("sequence.showThroughEdits", false),
        ("markers.rippleSequenceMarkers", false),
        ("markers.copyPasteIncludesSequenceMarkers", false),
    ] {
        assert_eq!(checked(&mut d, id), json!(on), "{id} before");
        d.menu(id);
        assert_eq!(checked(&mut d, id), json!(!on), "{id} after choosing it");
    }
    assert!(d.app().session.state.ripple_sequence_markers);
    d.menu("markers.rippleSequenceMarkers");
    assert_eq!(checked(&mut d, "markers.rippleSequenceMarkers"), json!(false));
    assert!(!d.app().session.state.ripple_sequence_markers);
    let enabled = |d: &mut Driver, id: &str| {
        let menus = d.ok("ui.menu.list", json!({}));
        menus.as_array().unwrap().iter().find(|m| m["id"] == id).unwrap()["enabled"].as_bool().unwrap()
    };
    d.exec("markers.markIn", json!({"seconds": 1.0}));
    assert!(enabled(&mut d, "edit.undo"));
    d.menu("edit.undo");
    assert!(enabled(&mut d, "edit.redo"));
    d.menu("edit.redo");
    assert!(enabled(&mut d, "edit.undo"));
}

#[test]
fn import_image_sequence_from_the_file_menu_and_media_browser() {
    let dir = std::env::temp_dir().join(format!("fc-ui-imgseq-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths: Vec<String> = (1..=5)
        .map(|n| {
            let p = dir.join(format!("plate_{n:03}.png"));
            image::RgbaImage::from_pixel(16, 9, image::Rgba([n as u8 * 40, 0, 0, 255])).save(&p).unwrap();
            p.to_string_lossy().to_string()
        })
        .collect();
    let mut d = Driver::new();
    let menus = d.ok("ui.menu.list", json!({}));
    let item = menus.as_array().unwrap().iter().find(|m| m["id"] == "file.importImageSequence").cloned().expect("File ▸ Import Image Sequence…");
    assert_eq!(item["path"], json!(["File"]));
    // File ▸ Import Image Sequence… with the first frame chosen
    let r = d.ok("ui.menu.invoke", json!({"id": "file.importImageSequence", "params": {"path": paths[0]}}));
    assert_eq!(r["imageSequences"][0]["frames"], 5);
    let id = ItemId(r["items"][0].as_u64().unwrap());
    let kind = d.app().session.project.item(id).unwrap().as_media().unwrap().info.kind;
    assert_eq!(kind, filmcraft_media::MediaKind::ImageSequence);
    // Media Browser ▸ Import as Image Sequence (the selection, from frame 3)
    d.exec("mediaBrowser.select", json!({"paths": [paths[2]]}));
    let r = d.ok("ui.menu.invoke", json!({"id": "file.importFromMediaBrowser", "params": {"imageSequence": true}}));
    assert_eq!(r["imageSequences"][0]["frames"], 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn find_dialog_goes_to_a_marker_in_another_sequence() {
    let mut d = Driver::new();
    let first = d.app().session.state.active_sequence.unwrap();
    d.exec("file.newSequence", json!({"name": "Second"}));
    let second = d.app().session.state.active_sequence.unwrap();
    assert_ne!(first, second);
    let marker =
        d.exec("markers.add", json!({"frame": 50, "name": "Needle drop", "comment": "licensed track", "color": "Cerulean"}))["marker"].as_u64().unwrap();
    d.exec("sequence.open", json!({"item": first.0}));
    d.menu("edit.find");
    d.click("find.scope.markers");
    for id in
        ["find.row.0.text", "find.markerIn.all", "find.markerIn.name", "find.markerIn.comment", "find.markerColor", "find.markerKind", "find.caseSensitive"]
    {
        assert!(d.has(id), "{id}");
    }
    d.click("find.markerIn.comment");
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "row.0.text", "value": "LICENSED"}]}));
    d.click("find.ok");
    let s = &d.app().session;
    let start = s.project.sequence(second).unwrap().markers.iter().find(|m| m.id.0 == marker).unwrap().start;
    assert_eq!(s.state.active_sequence, Some(second), "the marker's sequence opens");
    assert_eq!(s.playhead(), start, "with the playhead on the marker");
    assert!(d.dialog_open(), "Find stays open for Find Next");
}

#[test]
fn find_dialog_and_search_bins() {
    let mut d = Driver::new();
    d.ok("ui.set", json!({"focused": "Project"}));
    assert_eq!(d.menu("edit.find")["dialog"], "find");
    for id in
        ["find.scope.project", "find.row.0.column", "find.row.0.operator", "find.row.0.text", "find.row.1.text", "find.match.any", "find.ok", "find.cancel"]
    {
        assert!(d.has(id), "{id}");
    }
    d.ok(
        "ui.dialog.set",
        json!({"dialog": "top", "fields": [{"field": "row.0.column", "value": "Name"}, {"field": "row.0.operator", "value": "beginsWith"}, {"field": "row.0.text", "value": "Neon"}, {"field": "row.1.column", "value": "Name"}, {"field": "row.1.operator", "value": "contains"}, {"field": "row.1.text", "value": ""}]}),
    );
    d.click("find.ok");
    let neon = d.item_named("Neon_Loop.mov");
    assert_eq!(d.app().session.state.project_selection, vec![ItemId(neon)]);
    assert!(d.dialog_open(), "Find stays open until Done");
    d.click("find.cancel");
    assert!(!d.dialog_open());
    // A saved query with a third criterion, which the form does not show, keeps it when the form is accepted.
    let three = json!([
        {"column": "Name", "operator": "contains", "text": "o"},
        {"column": "Name", "operator": "contains", "text": ""},
        {"column": "Name", "operator": "beginsWith", "text": "Neon"},
    ]);
    d.exec("edit.find", json!({"scope": "project", "rows": three}));
    d.menu("edit.find");
    d.click("find.ok");
    let rows = d.app().session.state.find.as_ref().map(|f| f.query.rows.iter().map(|r| r.text.clone()).collect::<Vec<_>>());
    assert_eq!(rows, Some(vec!["o".to_string(), String::new(), "Neon".to_string()]), "the third criterion is kept");
    d.click("find.cancel");
    // timeline Find from the Timeline panel
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.menu("edit.find");
    assert_eq!(d.dialogs().as_array().unwrap().iter().find(|dialog| dialog["key"] == "find").unwrap()["fields"]["scope"], "timeline");
    // The timeline scope offers only the text: clip names and markers are matched by "contains".
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "row.0.text", "value": "forest"}]}));
    d.click("find.ok");
    assert_eq!(d.app().session.state.selection.len(), 1);
    d.click("find.cancel");

    // Create Search Bin, shown in the Project panel's list view with its live contents
    d.exec("project.view.set", json!({"view": "list"}));
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.menu("file.newSearchBin");
    assert!(d.has("searchBin.text") && d.has("searchBin.column"));
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "text", "value": "ocean"}, {"field": "name", "value": "Ocean shots"}]}));
    d.click("searchBin.ok");
    let bin = d.app().session.project.search_bins[0].id.0;
    d.frames(3);
    // the search bin is a folder row of the list (`project.searchBin.<id>`); its disclosure shows its matches
    let row = format!("project.searchBin.{bin}");
    assert!(d.has(&row), "{row}");
    let at = disclosure_click(&d.harness, &row).unwrap_or_else(|| panic!("{row} shows a disclosure"));
    d.ok("ui.click", at);
    d.frames(2);
    let ocean = d.item_named("Ocean_Sunset.mp4");
    let items = d.ok("ui.elements", json!({"prefix": format!("project.item.{ocean}")}));
    assert!(!items.as_array().unwrap().is_empty(), "listed under the expanded search bin: {items}");
    // its matches already count in their own bins: with nothing selected the count line counts each listed item once
    d.exec("project.select", json!({"items": []}));
    d.frames(2);
    let project = &d.app().session.project;
    let listed = project.items.values().filter(|item| filmcraft_engine::project_panel::listed(project, item)).count();
    let count = format!("{listed} items");
    let painted: Vec<String> = crate::support::painted_texts(&d.harness).iter().map(|shape| shape.galley.text().to_owned()).collect();
    assert!(painted.contains(&count), "the search bin adds nothing to the count line, which reads {count}");
    // its context menu deletes it as a search bin, and offers none of a bin's open modes
    d.ok("ui.click", json!({"id": row, "button": "right"}));
    d.frames(2);
    assert!(d.has("project.binMenu.deleteSearchBin"), "{:?}", d.ids("project.binMenu."));
    assert!(!d.has("project.binMenu.newTab") && !d.has("project.binMenu.clear"));
    d.click("project.binMenu.deleteSearchBin");
    d.frames(2);
    assert!(d.app().session.project.search_bins.is_empty(), "Delete Search Bin removes it");
}

#[test]
fn project_settings_video_display_updates_the_timeline() {
    let mut d = Driver::new();
    let before = d.find_element("timeline.timecode").unwrap()["value"].clone();
    let session = &d.app().session;
    let frame = session.sequence_rate().frame_at(session.playhead());
    d.menu("file.projectSettings.general");
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"videoDisplay", "value":"Frames"}));
    d.click("projectSettings.ok");
    assert_eq!(d.find_element("timeline.timecode").unwrap()["value"], frame.to_string());
    d.exec("edit.undo", json!({}));
    d.frames(3);
    assert_eq!(d.find_element("timeline.timecode").unwrap()["value"], before);
    assert_eq!(d.app().session.project.settings.video_display, filmcraft_time::TimeDisplay::Timecode);
}

#[test]
fn project_display_does_not_follow_a_switch_to_another_sequence() {
    let mut d = Driver::new();
    d.exec("sequence.settings", json!({"videoDisplay":"frames"}));
    d.menu("file.projectSettings.general");
    assert_eq!(d.dialogs()[0]["fields"]["videoDisplay"], "Frames");
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"videoDisplay", "value":"Feet + Frames 35mm"}));
    d.exec("file.newSequence", json!({"name":"Other"}));
    let before = d.app().session.project.clone();
    d.click("projectSettings.ok");
    assert!(d.dialog_open());
    assert_eq!(*d.app().session.project, *before);
}

#[test]
fn project_display_rejects_a_reused_sequence_id_in_a_new_project() {
    let mut d = Driver::new();
    let replace = |d: &mut Driver| {
        d.exec("file.newProject", json!({"force":true}));
        d.exec("file.newSequence", json!({"name":"First"}));
        d.app().session.state.active_sequence.expect("first sequence")
    };
    let original = replace(&mut d);
    d.menu("file.projectSettings.general");
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"videoDisplay", "value":"Frames"}));
    assert_eq!(replace(&mut d), original);
    let before = d.app().session.project.clone();
    d.click("projectSettings.ok");
    assert_eq!(*d.app().session.project, *before);
    assert!(d.dialog_open());
}

#[test]
fn project_display_rejects_a_reused_sequence_id_after_undo() {
    let mut d = Driver::new();
    d.exec("file.newSequence", json!({"name":"X"}));
    let first = d.app().session.state.active_sequence.expect("first sequence");
    d.menu("file.projectSettings.general");
    d.ok("ui.dialog.set", json!({"dialog":"top", "field":"videoDisplay", "value":"Frames"}));
    d.exec("edit.undo", json!({}));
    d.exec("file.newSequence", json!({"name":"Y"}));
    let second = d.app().session.state.active_sequence.expect("second sequence");
    assert_eq!(first, second, "undo gives the next sequence the ID back");
    let before = d.app().session.project.clone();
    d.click("projectSettings.ok");
    assert!(d.dialog_open());
    assert_eq!(*d.app().session.project, *before);
}

#[test]
fn project_settings_dialog() {
    let mut d = Driver::new();
    assert_eq!(d.menu("file.projectSettings.scratchDisks")["dialog"], "projectSettings");
    assert!(d.dialogs().as_array().unwrap().iter().any(|dialog| dialog["key"] == "projectSettings"));
    let tab = d.find_element("projectSettings.tab.scratchDisks").expect("the Scratch Disks tab");
    assert_eq!(tab["selected"], true, "the dialog opens on the tab the menu item names");
    for id in ["projectSettings.scratch.captured", "projectSettings.scratch.videoPreviews.browse", "projectSettings.scratch.autoSave.same"] {
        assert!(d.has(id), "{id}");
    }
    d.click("projectSettings.tab.general");
    for id in ["projectSettings.renderer", "projectSettings.videoDisplay", "projectSettings.titleSafe.horizontal", "projectSettings.captureFormat"] {
        assert!(d.has(id), "{id}");
    }
    d.ok(
        "ui.dialog.set",
        json!({"dialog": "top", "fields": [{"field": "titleSafe.horizontal", "value": 15.0}, {"field": "titleSafe.vertical", "value": 12.0}, {"field": "renderer", "value": filmcraft_engine::project_tools::RENDERER_SOFTWARE}, {"field": "scratch.captured", "value": "/tmp/fc-captured"}]}),
    );
    // a refused scratch path changes nothing: the dialog stays open and the general settings are as they were
    let before = d.app().session.project.settings.title_safe;
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "scratch.captured", "value": "file://192.0.2.1/s/cap"}]}));
    d.click("projectSettings.ok");
    assert!(d.dialog_open(), "a refused path keeps the dialog open");
    assert_eq!(d.app().session.project.settings.title_safe, before, "and applies none of its settings");
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "scratch.captured", "value": "/tmp/fc-captured"}]}));
    d.click("projectSettings.tab.ingest");
    assert!(d.has("projectSettings.ingest.enabled"));
    d.click("projectSettings.ok");
    assert!(!d.dialog_open());
    let st = d.app().session.project.settings.clone();
    assert_eq!(st.title_safe, (15.0, 12.0));
    assert_eq!(st.renderer, filmcraft_engine::project_tools::RENDERER_SOFTWARE);
    assert_eq!(st.scratch.captured.as_deref(), Some("/tmp/fc-captured"));
}

/// #29: File ▸ New ▸ Color Matte… asks for the color (and name, size, duration), and an existing
/// matte's color can be changed afterwards (double-click in the Project panel, or
/// `project.matteColor`), which used to leave every matte stuck at its first, dark grey color.
#[test]
fn color_matte_dialog_picks_and_changes_the_color() {
    let mut d = Driver::new();
    assert_eq!(d.menu("file.newColorMatte")["dialog"], "colorMatte");
    for id in ["colorMatte.color", "colorMatte.name", "colorMatte.width", "colorMatte.height", "colorMatte.seconds", "colorMatte.ok"] {
        assert!(d.has(id), "{id}");
    }
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "color", "value": [1.0, 0.5, 0.0]}, {"field": "name", "value": "Orange"}]}));
    d.click("colorMatte.ok");
    assert!(!d.dialog_open());
    let orange = d.item_named("Orange");
    assert_eq!(matte_color(&mut d, orange), "#ff8000");
    // change it: the dialog starts from the current color
    d.exec("project.select", json!({"items": [orange]}));
    assert_eq!(d.menu("project.matteColor")["dialog"], "matteColor");
    let dialogs = d.dialogs();
    let color = &dialogs.as_array().unwrap().iter().find(|dialog| dialog["key"] == "matteColor").unwrap()["fields"]["color"];
    assert!(color[0].as_f64().unwrap() > 0.99 && (color[1].as_f64().unwrap() - 0.5).abs() < 0.01 && color[2].as_f64().unwrap() < 0.01);
    assert!(d.has("matteColor.color"));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "color", "value": [32.0 / 255.0, 64.0 / 255.0, 192.0 / 255.0]}));
    d.click("matteColor.ok");
    assert_eq!(matte_color(&mut d, orange), "#2040c0");
    // without a Color Matte selected there is nothing to change
    let seq = d.app().session.state.active_sequence.unwrap().0;
    d.exec("project.select", json!({"items": [seq]}));
    assert_eq!(d.call("ui.menu.invoke", json!({"id": "project.matteColor"}))["ok"], json!(false));
    assert!(!d.dialog_open());
}

fn matte_color(d: &mut Driver, id: u64) -> String {
    let item = d.app().session.project.item(ItemId(id)).unwrap();
    let filmcraft_engine::project::ItemKind::Media(media) = &item.kind else { panic!("not media") };
    let filmcraft_engine::project::MediaRef::Generator(filmcraft_media::Generator::ColorMatte { color }) = &media.media else { panic!("not a matte") };
    filmcraft_color::to_hex(*color)
}

fn program_matte(d: &mut Driver) -> u64 {
    d.exec("file.newSequence", json!({"name": "Matte sampler", "width": 256, "height": 144, "fps": 30}));
    let item = d.exec("file.newColorMatte", json!({"color": "#28b46d", "seconds": 2}))["item"].as_u64().unwrap();
    d.exec("timeline.place", json!({"item": item, "track": "V1", "seconds": 0}));
    item
}

/// The color in the open Color Matte form `key`, as hex.
fn matte_draft_color(d: &mut Driver, key: &str) -> String {
    let dialogs = d.dialogs();
    let color = dialogs.as_array().unwrap().iter().find(|dialog| dialog["key"] == key).expect("the matte form is open")["fields"]["color"].clone();
    let [r, g, b] = [0, 1, 2].map(|i| color[i].as_f64().unwrap() as f32);
    filmcraft_color::to_hex([r, g, b, 1.0])
}

/// Waits for the draft color of the Color Matte form `key` to leave `original`; returns the picked color and whether
/// the "Sampled color" announcement showed with it. An announcement lives in the frame that makes it, so it is looked
/// for in the frame the color is first seen and in the one after.
fn picked_matte_color_announced(d: &mut Driver, key: &str, original: &str) -> (String, bool) {
    for _ in 0..600 {
        let color = matte_draft_color(d, key);
        if color != original {
            let label = format!("Sampled color {color}");
            let mut announced =
                d.harness.query_by_role_and_label(Role::Status, label.as_str()).is_some_and(|node| node.accesskit_node().live() == Live::Polite);
            if !announced {
                d.frames(1);
                announced = d.harness.query_by_role_and_label(Role::Status, label.as_str()).is_some_and(|node| node.accesskit_node().live() == Live::Polite);
            }
            return (color, announced);
        }
    }
    panic!("the color never reached the matte dialog");
}

fn picked_matte_color(d: &mut Driver, key: &str, original: &str) -> String {
    picked_matte_color_announced(d, key, original).0
}

#[test]
fn new_color_matte_uses_the_program_sample_when_confirmed() {
    let mut d = Driver::new();
    let program = program_matte(&mut d);
    let count = d.app().session.project.items.len();
    d.ok("ui.set", json!({"focused": "Project"}));
    d.menu("window.maximizeFrame");
    assert!(d.has("project.search"));
    assert!(!d.has("program.picture"), "the maximized Project panel hides Program");
    d.menu("file.newColorMatte");
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "name", "value": "Sampled matte"}));
    d.click("colorMatte.eyedropper");
    d.frames(3);
    assert!(d.has("program.picture"), "arming reveals the Program picture from the maximized layout");
    let [x, y, width, height] = d.element("program.picture").expect("Program picture");
    d.ok("ui.click", json!({"x": x + width * 0.5, "y": y + height * 0.5}));
    let picked = picked_matte_color(&mut d, "colorMatte", "#000000");
    let [red, green, blue, _] = filmcraft_color::parse_hex(&picked).unwrap();
    assert!(green > red && green > blue, "picked the green Program picture: {picked}");
    assert_eq!(d.app().session.project.items.len(), count, "the pick only changes the draft");
    d.click("colorMatte.ok");
    let added = d.item_named("Sampled matte");
    assert_eq!(matte_color(&mut d, added), picked);
    assert_ne!(added, program);
}

#[test]
fn editing_a_color_matte_can_cancel_the_pick_and_discard_a_sample() {
    let mut d = Driver::new();
    program_matte(&mut d);
    let item = d.exec("file.newColorMatte", json!({"color": "#ff6000"}))["item"].as_u64().unwrap();
    d.exec("project.select", json!({"items": [item]}));
    d.menu("project.matteColor");
    d.click("matteColor.eyedropper");
    d.ok("ui.focus", json!({"id": "matteColor.pickCenter"}));
    d.ok("ui.key", json!({"key": "Escape"}));
    assert!(d.dialog_open(), "Escape first ends sampling and keeps the editor open");
    assert!(!d.has("matteColor.pickCenter"));
    assert!(d.harness.get_by_role_and_label(Role::Button, "Eyedropper").is_focused());
    let original = matte_color(&mut d, item);
    d.click("matteColor.eyedropper");
    d.ok("ui.focus", json!({"id": "matteColor.pickCenter"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    let (picked, announced) = picked_matte_color_announced(&mut d, "matteColor", &original);
    assert_ne!(picked, original);
    assert!(announced, "the sampled color is announced politely");
    assert!(d.harness.get_by_role_and_label(Role::Button, "Eyedropper").is_focused());
    d.click("matteColor.cancel");
    assert_eq!(matte_color(&mut d, item), original, "Cancel discards the sampled draft");
}

#[test]
fn replacing_a_color_matte_pick_keeps_focus_in_the_other_matte_form() {
    let mut d = Driver::new();
    let item = program_matte(&mut d);
    d.exec("project.select", json!({"items": [item]}));
    d.menu("file.newColorMatte");
    d.click("colorMatte.eyedropper");
    assert!(d.has("colorMatte.pickCenter"));

    d.menu("project.matteColor");
    d.ok("ui.focus", json!({"id": "matteColor.eyedropper"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    let announced = (0..4).any(|_| {
        let node = d.harness.query_by_role_and_label(Role::Status, "Color picking stopped.");
        let polite = node.is_some_and(|node| node.accesskit_node().live() == Live::Polite);
        if !polite {
            d.frames(1);
        }
        polite
    });
    d.frames(3);
    assert!(d.has("matteColor.pickCenter"));
    assert!(!d.has("colorMatte.pickCenter"));
    let focus = d.ok("ui.inspect", json!({}))["keyboardFocus"].clone();
    assert_eq!(focus["elementIds"], json!(["matteColor.eyedropper"]));
    assert!(announced, "the replaced pick is announced politely");
}

#[test]
fn an_effect_pick_replacing_a_matte_pick_keeps_program_keyboard_focus() {
    let mut d = Driver::new();
    program_matte(&mut d);
    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.exec("effects.apply", json!({"effect": "Color Key"}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.frames(4);
    let effect = "effectControls.color_key.color.eyedropper";
    reveal_in_effect_controls(&mut d, effect, Drive::expect_rect);

    d.menu("file.newColorMatte");
    d.click("colorMatte.eyedropper");
    assert!(d.has("colorMatte.pickCenter"));
    d.ok("ui.focus", json!({"id": effect}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert!(d.harness.state().ui.eyedropper.is_some());
    assert!(!d.has("colorMatte.pickCenter"));
    let focus = d.ok("ui.inspect", json!({}))["keyboardFocus"].clone();
    assert_eq!(focus["label"], "Picture", "the Program canvas keeps keyboard focus");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    assert!(d.harness.state().ui.eyedropper.is_none());

    d.click("colorMatte.eyedropper");
    assert!(d.has("colorMatte.pickCenter"));
    d.ok("ui.focus", json!({"id": focus["widgetId"]}));
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    assert!(!d.has("colorMatte.pickCenter"));
    assert!(d.harness.get_by_role_and_label(Role::Button, "Eyedropper").is_focused(), "a matte pick dismissed from Program returns focus");
}

#[test]
fn color_matte_eyedropper_stops_when_the_trim_monitor_replaces_program() {
    let mut d = Driver::new();
    program_matte(&mut d);
    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    d.menu("file.newColorMatte");
    d.click("colorMatte.eyedropper");
    assert!(d.has("colorMatte.pickCenter"));

    d.exec("trim.selectEditPoint", json!({"clip": clip, "edge": "out", "kind": "trim"}));
    // an announcement lives in the frame that makes it: look right away, then after one more frame
    let announcement = "Color picking stopped. Clear the edit point selection to sample a color.";
    if d.harness.query_by_role_and_label(Role::Status, announcement).is_none() {
        d.frames(1);
    }
    assert_eq!(d.harness.get_by_role_and_label(Role::Status, announcement).accesskit_node().live(), Live::Polite);
    d.frames(2);
    assert!(d.harness.get_by_role_and_label(Role::Button, "Eyedropper").accesskit_node().is_disabled());
    assert!(d.harness.query_by_label("Clear the edit point selection to sample a color.").is_some());
    assert!(!d.has("colorMatte.pickCenter"));

    d.exec("trim.clear", json!({}));
    d.frames(2);
    assert!(!d.harness.get_by_role_and_label(Role::Button, "Eyedropper").accesskit_node().is_disabled());
    assert!(!d.has("colorMatte.pickCenter"), "returning to Program leaves the picker disarmed");
}

#[test]
fn color_matte_eyedropper_announces_when_a_maximized_panel_hides_program() {
    let mut d = Driver::new();
    program_matte(&mut d);
    d.menu("file.newColorMatte");
    d.click("colorMatte.eyedropper");
    assert!(d.has("colorMatte.pickCenter"));

    d.ok("ui.set", json!({"focused": "Project"}));
    // an announcement lives in the frame that makes it: look right away, then after one more frame
    d.menu_settle("window.maximizeFrame", 0);
    let announcement = "Color picking stopped. Show the Program picture to sample a color.";
    if d.harness.query_by_role_and_label(Role::Status, announcement).is_none() {
        d.frames(1);
    }
    assert_eq!(d.harness.get_by_role_and_label(Role::Status, announcement).accesskit_node().live(), Live::Polite);
    d.frames(3);
    assert!(!d.has("colorMatte.pickCenter"), "the pick ended");
    assert!(d.harness.get_by_role_and_label(Role::Button, "Eyedropper").is_focused(), "an enabled Eyedropper takes the focus back");
}

#[test]
fn color_matte_eyedropper_announces_when_full_screen_program_monitor_hides_the_canvas_tool() {
    let mut d = Driver::new();
    program_matte(&mut d);
    d.menu("file.newColorMatte");
    d.click("colorMatte.eyedropper");
    assert!(d.has("colorMatte.pickCenter"));

    d.menu_settle("view.fullScreenProgram", 0);
    // an announcement lives in the frame that makes it: look right away, then after one more frame
    let announcement = "Color picking stopped. Leave Full Screen Program Monitor to sample a color.";
    if d.harness.query_by_role_and_label(Role::Status, announcement).is_none() {
        d.frames(1);
    }
    assert_eq!(d.harness.get_by_role_and_label(Role::Status, announcement).accesskit_node().live(), Live::Polite);
    d.frames(2);
    assert!(d.harness.state().ui.matte_eyedropper.is_none(), "the pick ended");
    assert!(d.harness.get_by_role_and_label(Role::Button, "Eyedropper").accesskit_node().is_disabled());
    assert!(d.harness.query_by_label("Leave Full Screen Program Monitor to sample a color.").is_some());

    d.menu("view.fullScreenProgram");
    d.frames(2);
    assert!(!d.harness.get_by_role_and_label(Role::Button, "Eyedropper").accesskit_node().is_disabled());
}

#[test]
fn a_color_matte_editor_left_open_does_not_edit_the_replacement_projects_matte() {
    let mut d = Driver::new();
    // two fresh projects number their first items alike
    d.exec("file.newProject", json!({"name": "First", "force": true}));
    let item = d.exec("file.newColorMatte", json!({"color": "#ff6000"}))["item"].as_u64().unwrap();
    d.exec("project.select", json!({"items": [item]}));
    d.menu("project.matteColor");
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "color", "value": [32.0 / 255.0, 64.0 / 255.0, 192.0 / 255.0]}));
    assert!(d.dialog_open());

    d.exec("file.newProject", json!({"name": "Replacement", "force": true}));
    let replacement = d.exec("file.newColorMatte", json!({"color": "#00ff00"}))["item"].as_u64().unwrap();
    assert_eq!(replacement, item, "the replacement project reuses the item id");
    d.frames(3);
    assert!(!d.dialog_open(), "the editor of the replaced project closed");
    assert!(!d.has("matteColor.ok"));
    assert_eq!(matte_color(&mut d, replacement), "#00ff00", "the replacement's matte keeps its color");
}

/// A 24 × 16 RGGB DNG of a flat grey (12-bit, lossless JPEG): camera raw footage.
fn dng() -> Vec<u8> {
    use filmcraft_dng::tiff::tags;
    use filmcraft_dng::writer::{Compression, Options, Value, write};
    let o = Options {
        width: 24,
        height: 16,
        bits: 12,
        compression: Compression::LosslessJpeg { predictor: 1, components: 2, restart_lines: 0, pt: 0 },
        raw_tags: vec![(tags::WHITE_LEVEL, Value::Short(vec![4095]))],
        main_tags: vec![(tags::AS_SHOT_NEUTRAL, Value::rationals(&[1.0, 1.0, 1.0]))],
        ..Default::default()
    };
    write(&vec![1000u16; 24 * 16], &o)
}

/// Clip ▸ Source Settings… edits camera raw footage (white balance, exposure, demosaic) as one
/// undo step; for other footage it only says why there are no source settings.
#[test]
fn source_settings_dialog_for_camera_raw() {
    let mut d = Driver::new();
    let dir = std::env::temp_dir().join(format!("filmcraft-source-settings-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("A001_C001_still.dng");
    std::fs::write(&path, dng()).unwrap();
    let r = d.exec("file.import", json!({"paths": [path.to_string_lossy()]}));
    let id = r["items"][0].as_u64().unwrap();
    d.exec("project.select", json!({"items": [id]}));
    assert_eq!(d.menu("clip.sourceSettings")["dialog"], "sourceSettings");
    for k in ["whiteBalance.asShot", "whiteBalance.custom", "exposure", "demosaic.high", "demosaic.fast", "reset", "ok", "cancel"] {
        assert!(d.has(&format!("sourceSettings.{k}")), "{k}");
    }
    assert!(!d.has("sourceSettings.temperature"), "As Shot has no temperature control");
    d.click("sourceSettings.whiteBalance.custom");
    assert!(d.has("sourceSettings.temperature") && d.has("sourceSettings.tint"));
    let fields: Vec<Value> =
        [("temperature", 4000.0), ("tint", 5.0), ("exposure", 1.0)].iter().map(|(field, value)| json!({"field": field, "value": value})).collect();
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": fields}));
    d.frames(2);
    d.click("sourceSettings.demosaic.fast");
    let undo = d.app().session.history.undo.len();
    d.click("sourceSettings.ok");
    assert!(!d.dialog_open());
    let raw = d.app().session.project.item(ItemId(id)).unwrap().as_media().unwrap().interpret.raw.unwrap();
    assert_eq!(raw.white_balance, filmcraft_dng::WhiteBalance::Custom { temperature: 4000.0, tint: 5.0 });
    assert_eq!((raw.exposure, raw.demosaic), (1.0, filmcraft_dng::DemosaicQuality::Fast));
    assert_eq!(d.app().session.history.undo.len(), undo + 1);
    // reopened, the dialog shows the item's settings; Reset to As Shot + OK develops as the file says
    d.menu("clip.sourceSettings");
    assert!(d.has("sourceSettings.temperature"));
    assert_eq!(d.source_settings()["exposure"], 1.0);
    d.click("sourceSettings.reset");
    d.click("sourceSettings.ok");
    assert!(d.app().session.project.item(ItemId(id)).unwrap().as_media().unwrap().interpret.raw.is_none());
    // several selected raw items: the dialog edits the first one only, and keeps a fractional
    // custom white balance as stored
    let path2 = dir.join("A001_C002_still.dng");
    std::fs::write(&path2, dng()).unwrap();
    let id2 = d.exec("file.import", json!({"paths": [path2.to_string_lossy()]}))["items"][0].as_u64().unwrap();
    d.exec("clip.sourceSettings", json!({"items": [id], "whiteBalance": "custom", "temperature": 4321.5, "tint": 2.25}));
    d.exec("project.select", json!({"items": [id, id2]}));
    d.menu("clip.sourceSettings");
    let params = d.source_settings();
    assert_eq!((params["temperature"].as_f64(), params["tint"].as_f64()), (Some(4321.5), Some(2.25)));
    // OK applies to the first item only: the second keeps no settings of its own
    d.click("sourceSettings.ok");
    assert!(d.app().session.project.item(ItemId(id2)).unwrap().as_media().unwrap().interpret.raw.is_none());
    d.exec("clip.sourceSettings", json!({"items": [id], "reset": true}));
    d.exec("project.select", json!({"items": [id]}));
    // Cancel changes nothing
    d.menu("clip.sourceSettings");
    d.click("sourceSettings.whiteBalance.custom");
    d.click("sourceSettings.cancel");
    assert!(!d.dialog_open());
    assert!(d.app().session.project.item(ItemId(id)).unwrap().as_media().unwrap().interpret.raw.is_none());
    // other footage: an information dialog
    let ocean = d.item_named("Ocean_Sunset.mp4");
    d.exec("project.select", json!({"items": [ocean]}));
    d.menu("clip.sourceSettings");
    assert!(d.has("sourceSettings.ok") && !d.has("sourceSettings.cancel") && !d.has("sourceSettings.exposure"));
    d.click("sourceSettings.ok");
    assert!(!d.dialog_open());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reveal_in_finder_opens_an_imported_clip() {
    let dir = std::env::temp_dir().join(format!("fc-ui-reveal-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("clip.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255])).save(&path).unwrap();
    let mut d = Driver::new();
    let item = d.exec("file.import", json!({"paths": [path.to_string_lossy()]}))["items"][0].as_u64().unwrap();
    assert!(!d.app().session.is_enabled("file.reveal"));
    d.exec("project.select", json!({"items": [item]}));
    assert!(d.app().session.is_enabled("file.reveal"));
    let r = d.ok("ui.menu.invoke", json!({"id": "file.reveal"}));
    let opened = craft::ui::runtime::frame::take_output(&d.harness.ctx).opened;
    assert_eq!(r["paths"][0], path.to_string_lossy().as_ref());
    assert!(opened.iter().any(|request| matches!(request, craft::ui::runtime::open::OpenRequest::Reveal(p) if *p == path)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A project saved for the first time is listed at the top of Home's Recent list and of File ▸
/// Open Recent, both of which reopen it; Clear Recent Files empties the list (#1461).
#[test]
fn saved_projects_are_listed_in_home_and_open_recent() {
    let dir = std::env::temp_dir().join(format!("fc-ui-recent-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("first cut.fcproj").to_string_lossy().to_string();
    let b = dir.join("second cut.fcproj").to_string_lossy().to_string();
    let mut d = Driver::new();
    d.exec("file.saveAs", json!({"path": a}));
    d.exec("file.newProject", json!({"name": "Second"}));
    d.exec("file.saveAs", json!({"path": b}));
    let menus = d.ok("ui.menu.list", json!({}));
    let recent: Vec<&Value> = menus.as_array().unwrap().iter().filter(|m| m["path"] == json!(["File", "Open Recent"])).collect();
    let labels: Vec<&str> = recent.iter().map(|m| m["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["second cut.fcproj", "first cut.fcproj", "Clear Recent Files"]);
    assert_eq!(recent[0]["id"], "file.openRecent.0");
    // File ▸ Open Recent reopens the older one, which moves to the top
    d.menu("file.openRecent.1");
    assert_eq!(d.app().session.path.as_deref(), Some(a.as_str()));
    assert_eq!(d.app().session.prefs.general.recent_projects, [a.clone(), b.clone()]);
    // Home lists them too, newest first, and a click opens one
    d.click("header.home");
    let tree = d.ok("ui.accessTree", json!({}));
    let rows = tree["nodes"].as_array().unwrap();
    // The node list is not in reading order: walk the tree from its root (or from the nodes no other node holds).
    let by_id: std::collections::HashMap<u64, &Value> = rows.iter().filter_map(|row| row["id"].as_u64().map(|id| (id, row))).collect();
    let held: std::collections::HashSet<u64> = rows.iter().flat_map(|row| row["children"].as_array().into_iter().flatten().filter_map(Value::as_u64)).collect();
    let mut pending: Vec<u64> = match tree["root"].as_u64() {
        Some(root) => vec![root],
        None => rows.iter().filter_map(|row| row["id"].as_u64()).filter(|id| !held.contains(id)).collect::<Vec<_>>().into_iter().rev().collect(),
    };
    let mut reading = Vec::new();
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = pending.pop() {
        let Some(row) = by_id.get(&id).copied() else { continue };
        if seen.insert(id) {
            reading.push(row);
            pending.extend(row["children"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect::<Vec<_>>().into_iter().rev());
        }
    }
    // Each recent file is one list row whose name starts with the file's name (its folder follows).
    let row_of = |file: &str| {
        reading
            .iter()
            .position(|row| row["role"] == "ListItem" && row["name"].as_str().is_some_and(|name| name.starts_with(file)))
            .unwrap_or_else(|| panic!("a Home row for {file}"))
    };
    let (first, second) = (row_of("first cut.fcproj"), row_of("second cut.fcproj"));
    assert!(first < second, "most recent project appears first");
    let second_id = reading[second]["id"].clone();
    d.ok("ui.click", json!({"id": second_id}));
    d.frames(3);
    assert_eq!(d.app().session.path.as_deref(), Some(b.as_str()));
    // Clear Recent Files empties both lists
    d.menu("file.clearRecent");
    assert!(d.app().session.prefs.general.recent_projects.is_empty());
    let menus = d.ok("ui.menu.list", json!({}));
    let clear = menus.as_array().unwrap().iter().find(|m| m["id"] == "file.clearRecent").cloned().expect("Clear Recent Files");
    assert_eq!(clear["enabled"], false);
    assert!(!menus.as_array().unwrap().iter().any(|m| m["id"].as_str().is_some_and(|id| id.starts_with("file.openRecent."))));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn saving_the_project_says_where_in_the_status_bar() {
    let dir = std::env::temp_dir().join(format!("fc-ui-saved-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut d = Driver::new();
    let status = |d: &mut Driver| d.app().ui.status.clone();
    let first = dir.join("first.fcproj").to_string_lossy().to_string();
    d.ok("ui.menu.invoke", json!({"id": "file.saveAs", "params": {"path": first}}));
    assert!(status(&mut d).contains(&first));
    d.app().ui.status.clear();
    d.menu("file.save");
    assert!(status(&mut d).contains(&first));
    d.app().ui.status.clear();
    d.menu("file.saveAll");
    assert!(status(&mut d).contains(&first));
    let copy = dir.join("copy.fcproj").to_string_lossy().to_string();
    d.ok("ui.menu.invoke", json!({"id": "file.saveCopy", "params": {"path": copy}}));
    assert!(status(&mut d).contains(&copy));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The header lays out as production's: the menus follow the Import / Edit / Export tabs at the
/// bar's start, and the document title shows in the gap between the menus and the end controls.
/// A mode tab strip that fills the row pushed the menus toward the end and left the title no room.
#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS shows the menus in the system menu bar, not in the window")]
fn the_menus_follow_the_mode_tabs_and_the_title_sits_between_them_and_the_end() {
    use crate::support::egui_rect;
    let mut d = Driver::new();
    let export = egui_rect(d.expect_rect("header.mode.export"));
    let file = egui_rect(d.expect_rect("menu.File"));
    let help = egui_rect(d.expect_rect("menu.Help"));
    let discord = egui_rect(d.expect_rect("header.discord"));
    assert!(file.left() >= export.right(), "File {file:?} comes after Export {export:?}");
    assert!(file.left() - export.right() < file.width(), "File {file:?} follows Export {export:?} with no room between");
    let name = d.app().session.project.name.clone();
    let shown = if d.app().session.is_dirty() { format!("{name} - Edited") } else { name };
    use egui_kittest::kittest::Queryable as _;
    // The bar itself is named with the title too; the title's text is the narrower node.
    let title = d
        .harness
        .query_all_by_label(&shown)
        .map(|node| node.rect())
        .min_by(|a, b| a.width().total_cmp(&b.width()))
        .unwrap_or_else(|| panic!("the title {shown} shows apart from the bar"));
    assert!(title.left() >= help.right() && title.right() <= discord.left(), "the title {title:?} lies between Help {help:?} and Discord {discord:?}");
}

/// Undo and Copy invoked as menu commands while a text field has the keyboard (the Project search) go to the field,
/// whatever panel has focus: the project's last edit stays and the selected clips are not copied.
#[test]
fn edit_commands_reach_a_focused_text_field() {
    let mut d = Driver::new();
    d.exec("markers.markIn", json!({"seconds": 1.0}));
    let history = |d: &mut Driver| d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    let before = history(&mut d);
    let clip = d.app().session.active_sequence().unwrap().all_tracks().find_map(|t| t.items.first().map(|i| i.id.0)).expect("a clip");
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.click("project.search");
    d.ok("ui.type", json!({"text": "abc"}));
    d.frames(2);
    d.app().ui.focused = filmcraft_ui_egui::dock::PanelKind::Timeline;
    d.ok("ui.menu.invoke", json!({"id": "edit.copy", "params": {}}));
    d.frames(2);
    assert!(d.app().session.state.clipboard.is_empty(), "Copy took the field's text, not the clip");
    d.ok("ui.menu.invoke", json!({"id": "edit.undo", "params": {}}));
    d.frames(2);
    assert_eq!(history(&mut d), before, "Undo went to the field, not the project");
}

/// Window ▸ <panel> is checked while the panel is open.
#[test]
fn window_panel_rows_show_whether_the_panel_is_open() {
    let mut d = Driver::new();
    let checked = |d: &mut Driver| {
        let menus = d.ok("ui.menu.list", json!({}));
        menus.as_array().unwrap().iter().find(|m| m["id"] == "window.panel.Project").expect("Window ▸ Project")["checked"].clone()
    };
    assert_eq!(checked(&mut d), json!(true));
    d.ok("ui.panel.close", json!({"panel": "Project"}));
    d.frames(2);
    assert_eq!(checked(&mut d), json!(false));
}

/// The header's Export tab and Progress button stop Program and Source playback before Export, which only previews.
#[test]
fn the_export_tab_and_progress_button_stop_playback() {
    for control in ["header.mode.export", "header.notifications"] {
        let mut d = Driver::new();
        d.app().play(1.0);
        assert!(d.app().playback.playing, "the premise: Program plays");
        d.click(control);
        d.frames(2);
        assert_eq!(d.app().ui.mode, filmcraft_ui_egui::state::Mode::Export, "{control} enters Export");
        assert!(!d.app().playback.playing && !d.app().source_playback.clock.playing, "{control} stopped playback");
    }
}

/// In a translated interface, Find's marker Color list names the preset colours as the marker menu
/// does, while the colour it searches for stays the stable name the command takes.
#[test]
fn find_dialog_marker_colors_are_translated_and_search_by_their_stable_name() {
    use filmcraft_ui_egui::i18n::{I18N, code_lang};
    let mut d = Driver::new();
    let german = code_lang("de").unwrap_or_else(|| panic!("de is offered"));
    let cerulean = I18N.t(german, "Cerulean").to_owned();
    assert_ne!(cerulean, "Cerulean", "the test needs a colour the German catalog translates");
    let marker = d.exec("markers.add", json!({"frame": 40, "name": "Pickup", "color": "Cerulean"}))["marker"].as_u64().unwrap();
    d.exec("markers.add", json!({"frame": 10, "name": "Pickup", "color": "Rose"}));
    d.exec("prefs.set", json!({"key": "general.interfaceLanguage", "value": "de"}));
    d.menu("edit.find");
    d.click("find.scope.markers");
    d.click("find.markerColor");
    d.frames(2);
    let option = d.ok("ui.elements", json!({"prefix": "find.markerColor.Cerulean"}));
    assert_eq!(option[0]["label"], json!(cerulean), "translated, as in the marker menu: {option}");
    d.click("find.markerColor.Cerulean");
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "row.0.text", "value": "Pickup"}]}));
    d.click("find.ok");
    let s = &d.app().session;
    let seq = s.state.active_sequence.unwrap();
    let start = s.project.sequence(seq).unwrap().markers.iter().find(|m| m.id.0 == marker).unwrap().start;
    assert_eq!(s.playhead(), start, "the Cerulean marker is found, not the Rose one before it");
}
