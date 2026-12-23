//! What plays or scrubs is of the project that is open: it stops when another one opens, and not when it is saved.

use std::sync::{Arc, Mutex};

use filmcraft_engine::Session;
use serde_json::{Value, json};

use super::*;
use crate::scrub::tests::{Fill, Out};

/// The app with a saved project, in a folder of its own, and what its output was started with.
struct Opened {
    app: Box<FilmcraftApp>,
    ctx: egui::Context,
    fill: Arc<Mutex<Option<Fill>>>,
    folder: tempfile::TempDir,
}

impl Opened {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let mut session = Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        session.prefs.audio.scrub_audio = true;
        let ctx = egui::Context::default();
        let mut app = Box::new(FilmcraftApp::new(session, &ctx));
        app.fonts_ready = true;
        let fill: Arc<Mutex<Option<Fill>>> = Arc::default();
        app.audio = Some(Box::new(Out { fill: fill.clone() }));
        let mut opened = Self { app, ctx, fill, folder };
        opened.run("file.saveAsTemplate", json!({"path": opened.path("template")}));
        opened.run("file.saveAs", json!({"path": opened.path("project")}));
        opened
    }

    fn path(&self, name: &str) -> String {
        self.folder.path().join(format!("{name}.fcproj")).to_string_lossy().into_owned()
    }

    /// Run a command as any part of the app may: on the session, which tells the interface nothing.
    fn run(&mut self, command: &str, params: Value) {
        self.app.session.execute(command, params).unwrap_or_else(|e| panic!("{command}: {e}"));
        self.pass();
    }

    fn pass(&mut self) {
        self.app.logic_inner(&self.ctx);
    }

    fn sounds(&self) -> bool {
        self.fill.lock().unwrap().is_some()
    }

    fn start(&mut self, what: What) {
        let app = &mut *self.app;
        match what {
            What::Program => {
                app.play(1.0);
                app.end_preroll(app.now());
            }
            What::Source => {
                let clip = app.session.project.items.values().find(|i| i.as_media().is_some_and(|m| m.info.has_audio())).unwrap().id;
                app.session.execute("source.open", json!({"item": clip.0})).unwrap();
                app.play_source().unwrap();
            }
            What::Scrub => {
                for frame in [48, 60] {
                    app.session.set_playhead(app.session.sequence_rate().tick_of(frame));
                    app.scrub_tick(0.0, true, false);
                }
            }
        }
        self.pass();
        assert!(self.sounds(), "the premise: {what:?} is heard");
    }
}

#[derive(Clone, Copy, Debug)]
enum What {
    Program,
    Source,
    Scrub,
}

const ALL: [What; 3] = [What::Program, What::Source, What::Scrub];

#[test]
fn what_plays_or_scrubs_stops_when_another_project_opens() {
    let ways = |o: &Opened| {
        [
            ("file.open", json!({"path": o.path("project")})),
            ("file.revert", json!({})),
            ("file.newProject", json!({})),
            ("file.newProject", json!({"path": o.path("new")})),
            ("file.openDemoProject", json!({})),
            ("file.newProjectFromTemplate", json!({"template": o.path("template")})),
            ("file.closeProject", json!({})),
        ]
    };
    for what in ALL {
        for way in 0..ways(&Opened::new()).len() {
            let mut o = Opened::new();
            let (command, params) = ways(&o)[way].clone();
            o.start(what);
            o.run(command, params);
            assert!(!o.sounds(), "{what:?}, {command}: the sound must stop");
            assert!(!o.app.transport_running() && !o.app.scrub.is_open(), "{what:?}, {command}: the interface must not go on playing");
        }
    }
}

#[test]
fn what_plays_or_scrubs_goes_on_when_the_project_is_saved() {
    for what in ALL {
        let mut o = Opened::new();
        o.start(what);
        for (command, params) in
            [("file.save", json!({})), ("file.saveCopy", json!({"path": o.path("copy")})), ("file.saveAs", json!({"path": o.path("renamed")}))]
        {
            o.run(command, params);
            assert!(o.sounds(), "{what:?}, {command}: the sound must go on");
            assert!(o.app.transport_running() || o.app.scrub.is_open(), "{what:?}, {command}: the interface must go on playing");
        }
    }
}

/// The rest of the pass that opens a project draws it, before anything else follows it.
#[test]
fn the_pass_that_opens_a_project_draws_its_pictures_from_its_own_media() {
    let command = |o: &mut Opened| {
        crate::menus::invoke(&mut o.app, &o.ctx, "file.openDemoProject", json!({})).unwrap();
    };
    let dialog = |o: &mut Opened| {
        panels::new_project::Request::unsaved("New").create(&mut o.app, false).unwrap();
    };
    let system = |o: &mut Opened| {
        let path = o.folder.path().join("template.fcproj");
        let (requests, sender) = craft::platform::open::FileIntake::new(craft::host::Wake::new(|| {}));
        o.app.os_requests = Some(std::rc::Rc::new(requests));
        sender.open(vec![path]);
        o.pass();
    };
    for (way, open) in [("a command", &command as &dyn Fn(&mut Opened)), ("New Project", &dialog), ("the system", &system)] {
        let mut o = Opened::new();
        o.pass();
        let before = o.app.session.media.clone();
        open(&mut o);
        assert!(!Arc::ptr_eq(&o.app.session.media, &before), "the premise: another project opened by {way}: {}", o.app.ui.status);
        assert!(Arc::ptr_eq(&o.app.frames.pool, &o.app.session.media), "{way}");
        assert!(o.app.frames.wakes_ui(), "{way}: a finished picture must wake the window");
    }
}

/// An automation client opens a project and plays it without waiting for a pass in between, and so may a menu command.
#[test]
fn playback_asked_for_right_after_a_project_opens_plays_it() {
    let control = |o: &mut Opened| {
        let (request, _reply) = crate::control::ControlRequest::new("ui.playback", json!({"action": "toggle"}));
        crate::control::handle(&mut o.app, &o.ctx, &request);
    };
    let menu = |o: &mut Opened| {
        crate::menus::invoke(&mut o.app, &o.ctx, "playback.toggle", json!({"monitor": "program"})).unwrap();
    };
    for toggle in [&control as &dyn Fn(&mut Opened), &menu] {
        let mut o = Opened::new();
        o.start(What::Program);
        o.app.session.execute("file.openDemoProject", json!({})).unwrap();
        toggle(&mut o);
        assert!(o.app.playback.playing, "the project before stops, and the one that opened plays");
        o.pass();
        assert!(o.app.playback.playing, "and it plays on");
    }
}
