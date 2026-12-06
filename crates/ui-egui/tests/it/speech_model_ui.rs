//! Headless UI tests of the speech model download dialog (G19). Never on the network: Download is
//! clicked only in a build without model downloads, where it reports why in the dialog.

use std::sync::mpsc::{Sender, channel};

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use filmcraft_engine::Session;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

struct Driver {
    harness: Harness<'static, FilmcraftApp>,
    tx: Sender<ControlRequest>,
}

impl Driver {
    fn demo() -> Self {
        let mut session = Session::default();
        session.execute("file.openDemoProject", json!({})).expect("demo project");
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session).with_control(rx);
        // the window hosts the craft runtime: install it headless, as the other UI tests do
        let harness = Harness::builder().with_size(egui::vec2(1600.0, 980.0)).with_step_dt(1.0 / 60.0).with_max_steps(10_000).build_eframe(move |cc| {
            filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
            app
        });
        let mut d = Driver { harness, tx };
        d.frames(4);
        d
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            let ctx = self.harness.ctx.clone();
            let mut raw = std::mem::take(self.harness.input_mut());
            eframe::App::raw_input_hook(self.harness.state_mut(), &ctx, &mut raw);
            *self.harness.input_mut() = raw;
            self.harness.step();
        }
    }

    fn ok(&mut self, method: &str, params: Value) -> Value {
        let (req, reply) = ControlRequest::new(method, params.clone());
        self.tx.send(req).unwrap();
        for _ in 0..600 {
            self.frames(1);
            if let Ok(v) = reply.try_recv() {
                assert_eq!(v["ok"], json!(true), "{method} {params} failed: {v}");
                return v["result"].clone();
            }
        }
        panic!("no reply to {method} {params}");
    }

    fn click(&mut self, id: &str) {
        self.ok("ui.click", json!({"id": id}));
        self.frames(2);
    }

    fn app(&mut self) -> &mut FilmcraftApp {
        self.harness.state_mut()
    }

    fn label(&mut self, id: &str) -> String {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        v.as_array().unwrap().iter().find(|e| e["id"] == json!(id)).map(|e| e["label"].as_str().unwrap_or("").to_string()).unwrap_or_default()
    }
}

#[test]
fn the_download_dialog_names_the_model_licence_and_can_be_cancelled() {
    let mut d = Driver::demo();
    let model = filmcraft_engine::transcript::find_model("whisper-base").unwrap();
    d.app().ui.speech_download = Some(filmcraft_ui_egui::state::SpeechDownload {
        model: model.id.into(),
        then_command: "transcript.generate".into(),
        then_params: json!({}),
        ..Default::default()
    });
    d.frames(3);
    // both licences are disclosed, each linked to its terms: the weights' and the files'
    assert!(!d.label("speechModel.license.weights").is_empty(), "the weights' licence is shown");
    assert!(!d.label("speechModel.license.files").is_empty(), "the files' licence is shown");
    assert!(!d.label("speechModel.download").is_empty(), "Download and Transcribe is offered");
    // agents see the open dialog in `ui.inspect`
    let shown = d.ok("ui.inspect", json!({}))["ui"]["speech_download"].clone();
    assert_eq!(shown["model"], json!(model.id), "{shown}");
    // a build with downloads (the app's default features, unified into this test when built
    // together) would really download: only a build without them is checked here, offline
    // and so would a computer that already has the model (Download then transcribes)
    let installed = filmcraft_engine::transcript::selected_model(&d.app().session).is_some_and(|(_, installed)| installed);
    if d.app().session.is_enabled("transcript.downloadModel") || installed {
        d.click("speechModel.cancel");
        assert!(d.app().ui.speech_download.is_none(), "Cancel closes it");
        return;
    }
    // this build has no downloads: the dialog says so and starts nothing
    d.click("speechModel.download");
    d.frames(2);
    let dl = d.app().ui.speech_download.clone().unwrap();
    assert!(dl.job.is_none() && dl.error.contains("not available in this build"), "{dl:?}");
    assert!(d.app().session.jobs.is_empty());
    assert!(d.app().session.project.transcripts.is_empty(), "nothing was transcribed");
    d.click("speechModel.cancel");
    assert!(d.app().ui.speech_download.is_none(), "Cancel closes it");
}

/// While another download of the model is running or still stopping after Cancel, the dialog
/// says so and offers no Download, so two downloads never write the same files; once it ends,
/// Download comes back.
#[test]
fn a_download_still_ending_holds_back_another() {
    let mut d = Driver::demo();
    let model = filmcraft_engine::transcript::find_model("whisper-tiny").unwrap();
    let mark = filmcraft_engine::transcript::InFlight::start(model.id).expect("nothing else downloads in this test");
    d.app().ui.speech_download = Some(filmcraft_ui_egui::state::SpeechDownload {
        model: model.id.into(),
        then_command: "transcript.generate".into(),
        then_params: json!({}),
        ..Default::default()
    });
    d.frames(3);
    assert!(!d.label("speechModel.stopping").is_empty(), "the wait is explained");
    assert!(d.label("speechModel.download").is_empty(), "no second download is offered");
    drop(mark);
    d.frames(3);
    assert!(d.label("speechModel.stopping").is_empty());
    assert!(!d.label("speechModel.download").is_empty(), "Download is offered again");
    assert!(!d.label("speechModel.ready").is_empty(), "and the dialog says so");
    d.click("speechModel.cancel");
}

/// A finished download transcribes what was asked for, but not in a project opened meanwhile or
/// after Cancel (even a click in the frame it finishes); a failed one shows its error instead.
#[test]
fn a_finished_download_transcribes_only_in_the_same_project() {
    let mut d = Driver::demo();
    let model = filmcraft_engine::transcript::find_model("whisper-base").unwrap();
    let job = |d: &mut Driver, error: Option<&str>| {
        let progress = std::sync::Arc::new(filmcraft_export::Progress::default());
        *progress.error.lock().unwrap() = error.map(str::to_string);
        progress.finished.store(true, std::sync::atomic::Ordering::Release);
        let id = 9_000 + d.app().session.jobs.len() as u64;
        d.app().session.jobs.push(filmcraft_engine::Job { id, label: "Downloading test".into(), progress, result: Default::default() });
        id
    };
    let item = d.app().session.project.items.keys().next().copied().unwrap().0;
    // a failure: the error shows, nothing runs
    let id = job(&mut d, Some("connection reset"));
    let epoch = d.app().session.document_epoch;
    d.app().ui.speech_download = Some(filmcraft_ui_egui::state::SpeechDownload {
        model: model.id.into(),
        job: Some(id),
        then_command: "transcript.generate".into(),
        then_params: json!({"items": [item]}),
        epoch,
        ..Default::default()
    });
    d.frames(3);
    let dl = d.app().ui.speech_download.clone().expect("the dialog stays to show the failure");
    assert!(dl.failed && dl.error.contains("connection reset"), "{dl:?}");
    // success, but another project was opened during the download: nothing is transcribed
    let id = job(&mut d, None);
    d.app().ui.speech_download = Some(filmcraft_ui_egui::state::SpeechDownload {
        model: model.id.into(),
        job: Some(id),
        then_command: "transcript.generate".into(),
        then_params: json!({"items": [item]}),
        epoch: epoch.wrapping_sub(1),
        ..Default::default()
    });
    d.frames(3);
    assert!(d.app().ui.speech_download.is_none(), "the dialog closes");
    assert!(d.app().session.project.transcripts.is_empty(), "nothing was transcribed in the other project");
    assert!(d.app().ui.status.contains("Another project"), "{}", d.app().ui.status);
    // success, but Cancel was pressed as it finished: nothing more runs
    let id = job(&mut d, None);
    let progress = d.app().session.jobs.iter().find(|j| j.id == id).unwrap().progress.clone();
    progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    d.app().ui.status.clear();
    d.app().ui.speech_download = Some(filmcraft_ui_egui::state::SpeechDownload {
        model: model.id.into(),
        job: Some(id),
        then_command: "transcript.generate".into(),
        then_params: json!({"items": [item]}),
        epoch,
        ..Default::default()
    });
    d.frames(3);
    assert!(d.app().ui.speech_download.is_none(), "the dialog closes");
    assert!(d.app().ui.status.is_empty(), "nothing was started: {}", d.app().ui.status);
    assert!(d.app().session.project.transcripts.is_empty(), "nothing was transcribed");
    // success, read in the same frame as an Escape: the Escape wins, nothing runs
    let id = job(&mut d, None);
    d.app().ui.speech_download = Some(filmcraft_ui_egui::state::SpeechDownload {
        model: model.id.into(),
        job: Some(id),
        then_command: "transcript.generate".into(),
        then_params: json!({"items": [item]}),
        epoch,
        ..Default::default()
    });
    d.harness.input_mut().events.push(egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    });
    d.frames(1);
    assert!(d.app().ui.speech_download.is_none(), "the dialog closes");
    assert!(d.app().ui.status.is_empty(), "nothing was started: {}", d.app().ui.status);
    assert!(d.app().session.project.transcripts.is_empty(), "nothing was transcribed");
    // success, read in the same frame as a click on Cancel: the click wins, nothing runs
    let id = job(&mut d, None);
    let progress = d.app().session.jobs.iter().find(|j| j.id == id).unwrap().progress.clone();
    progress.finished.store(false, std::sync::atomic::Ordering::Release);
    d.app().ui.speech_download = Some(filmcraft_ui_egui::state::SpeechDownload {
        model: model.id.into(),
        job: Some(id),
        then_command: "transcript.generate".into(),
        then_params: json!({"items": [item]}),
        epoch,
        ..Default::default()
    });
    d.frames(3);
    assert!(d.app().ui.speech_download.is_some(), "still downloading");
    // the button goes down while it downloads and comes up in the frame the download finishes
    // (kittest's `click` would give each of its events a frame of its own)
    let cancel = d.harness.get_by_role_and_label(Role::Button, "Cancel").rect().center();
    let button = |pressed| egui::Event::PointerButton { pos: cancel, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    d.harness.input_mut().events.extend([egui::Event::PointerMoved(cancel), button(true)]);
    d.frames(1);
    assert!(d.app().ui.speech_download.is_some(), "still downloading");
    progress.finished.store(true, std::sync::atomic::Ordering::Release);
    d.harness.input_mut().events.push(button(false));
    d.frames(1);
    assert!(d.app().ui.speech_download.is_none(), "the dialog closes");
    assert!(d.app().ui.status.is_empty(), "nothing was started: {}", d.app().ui.status);
    assert!(d.app().session.project.transcripts.is_empty(), "nothing was transcribed");
    // success in the same project: the transcription asked for runs, with the parameters it was
    // pinned to (a model no build has, so it fails fast here instead of really transcribing)
    let pinned = json!({"items": [item], "model": "no-such-model"});
    let expected = d.app().session.execute("transcript.generate", pinned.clone()).unwrap_err().to_string();
    let id = job(&mut d, None);
    d.app().ui.speech_download = Some(filmcraft_ui_egui::state::SpeechDownload {
        model: model.id.into(),
        job: Some(id),
        then_command: "transcript.generate".into(),
        then_params: pinned,
        epoch,
        ..Default::default()
    });
    d.frames(3);
    assert!(d.app().ui.speech_download.is_none(), "the dialog closes");
    assert_eq!(d.app().ui.status, expected, "the pinned transcription ran");
}
