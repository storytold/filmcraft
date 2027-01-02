//! Headless UI tests of the speech model download notice in the Text panel's Transcript tab (G19). Never on the
//! network: Download is pressed only in a build without model downloads, where the notice reports why.

use crate::support::{Drive, Launch, driver};
use filmcraft_ui_egui::state::SpeechDownload;
use serde_json::json;

driver!(Driver);

impl Driver {
    /// The demo project with `download` asked for and the Transcript tab, where its notice shows, in front.
    fn asking(download: SpeechDownload) -> Self {
        let mut d = Driver::demo();
        d.app().ui.speech_download = Some(download);
        d.app().ui.text_tab = "Transcript".into();
        d.exec("window.panel.Text", json!({}));
        d.frames(3);
        d
    }

    /// The text an element reads, empty when it is not shown.
    fn label(&mut self, id: &str) -> String {
        self.find_element(id).and_then(|e| e["label"].as_str().map(str::to_string)).unwrap_or_default()
    }

    /// The notice's state line.
    fn state(&mut self) -> String {
        self.label("speechModel")
    }
}

/// A finished download job of the given outcome in the session's job list.
fn finished_job(d: &mut Driver, error: Option<&str>) -> (u64, std::sync::Arc<filmcraft_export::Progress>) {
    let id = 9_000 + d.app().session.jobs.len() as u64;
    let job = filmcraft_engine::Job::new(id, "Downloading test".into(), filmcraft_engine::JobKind::Other);
    *job.progress.error.lock().unwrap() = error.map(str::to_string);
    job.progress.finished.store(true, std::sync::atomic::Ordering::Release);
    let progress = job.progress.clone();
    d.app().session.jobs.push(job);
    (id, progress)
}

#[test]
fn the_download_notice_names_the_model_licence_and_can_be_cancelled() {
    let model = filmcraft_engine::transcript::find_model("whisper-base").unwrap();
    let mut d =
        Driver::asking(SpeechDownload { model: model.id.into(), then_command: "transcript.generate".into(), then_params: json!({}), ..Default::default() });
    // both licences are disclosed, each linked to its terms: the weights' and the files'
    assert!(!d.label("speechModel.license.weights").is_empty(), "the weights' licence is shown");
    assert!(!d.label("speechModel.license.files").is_empty(), "the files' licence is shown");
    assert!(!d.label("speechModel.download").is_empty(), "Download and Transcribe is offered");
    // agents see the request in `ui.inspect`
    let shown = d.ok("ui.inspect", json!({}))["ui"]["speech_download"].clone();
    assert_eq!(shown["model"], json!(model.id), "{shown}");
    // a build with downloads (the app's default features, unified into this test when built together) would really
    // download: only a build without them is checked here, offline; and so would a computer that already has the
    // model (Download then transcribes)
    let installed = filmcraft_engine::transcript::selected_model(&d.app().session).is_some_and(|(_, installed)| installed);
    if d.app().session.is_enabled("transcript.downloadModel") || installed {
        d.click("speechModel.cancel");
        assert!(d.app().ui.speech_download.is_none(), "Cancel closes it");
        return;
    }
    // this build has no downloads: the notice says so and starts nothing
    let before = d.state();
    d.click("speechModel.download");
    d.frames(2);
    let dl = d.app().ui.speech_download.clone().unwrap();
    assert!(dl.job.is_none() && dl.error.contains("not available in this build"), "{dl:?}");
    assert_ne!(d.state(), before, "the notice's state line changed to say why");
    assert!(d.app().session.jobs.is_empty());
    assert!(d.app().session.project.transcripts.is_empty(), "nothing was transcribed");
    d.click("speechModel.cancel");
    assert!(d.app().ui.speech_download.is_none(), "Cancel closes it");
    assert!(!d.has("speechModel"), "the notice is gone");
}

/// While another download of the model is running or still stopping after Cancel, the notice says so and offers no
/// Download, so two downloads never write the same files; once it ends, Download comes back.
#[test]
fn a_download_still_ending_holds_back_another() {
    let model = filmcraft_engine::transcript::find_model("whisper-tiny").unwrap();
    let mark = filmcraft_engine::transcript::InFlight::start(model.id).expect("nothing else downloads in this test");
    let mut d =
        Driver::asking(SpeechDownload { model: model.id.into(), then_command: "transcript.generate".into(), then_params: json!({}), ..Default::default() });
    let waiting = d.state();
    assert!(!waiting.is_empty(), "the notice shows");
    assert!(!d.has("speechModel.download"), "no second download is offered");
    drop(mark);
    d.frames(3);
    assert!(d.has("speechModel.download"), "Download is offered again");
    assert_ne!(d.state(), waiting, "and the notice says so");
    d.click("speechModel.cancel");
}

/// A finished download transcribes what was asked for, but not in a project opened meanwhile or after Cancel (even a
/// click in the pass it finishes); a failed one shows its error instead.
#[test]
fn a_finished_download_transcribes_only_in_the_same_project() {
    let model = filmcraft_engine::transcript::find_model("whisper-base").unwrap();
    let mut d = Driver::asking(SpeechDownload { model: model.id.into(), then_command: "transcript.generate".into(), ..Default::default() });
    let item = d.app().session.project.items.keys().next().copied().unwrap().0;
    let epoch = d.app().session.document_epoch;
    let ask = |d: &mut Driver, job: u64, then_params: serde_json::Value, epoch: u64| {
        d.app().ui.speech_download = Some(SpeechDownload {
            model: model.id.into(),
            job: Some(job),
            then_command: "transcript.generate".into(),
            then_params,
            epoch,
            ..Default::default()
        });
    };
    // a failure: the error shows, nothing runs
    let (id, _) = finished_job(&mut d, Some("connection reset"));
    ask(&mut d, id, json!({"items": [item]}), epoch);
    d.frames(3);
    let dl = d.app().ui.speech_download.clone().expect("the notice stays to show the failure");
    assert!(dl.failed && dl.error.contains("connection reset"), "{dl:?}");
    assert!(d.has("speechModel.download"), "Try Again is offered");
    // success, but another project was opened during the download: nothing is transcribed
    let (id, _) = finished_job(&mut d, None);
    ask(&mut d, id, json!({"items": [item]}), epoch.wrapping_sub(1));
    d.frames(3);
    assert!(d.app().ui.speech_download.is_none(), "the notice closes");
    assert!(d.app().session.project.transcripts.is_empty(), "nothing was transcribed in the other project");
    assert!(d.app().ui.status.contains("Another project"), "{}", d.app().ui.status);
    // success, but Cancel was pressed as it finished: nothing more runs
    let (id, progress) = finished_job(&mut d, None);
    progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    d.app().ui.status.clear();
    ask(&mut d, id, json!({"items": [item]}), epoch);
    d.frames(3);
    assert!(d.app().ui.speech_download.is_none(), "the notice closes");
    assert!(d.app().ui.status.is_empty(), "nothing was started: {}", d.app().ui.status);
    assert!(d.app().session.project.transcripts.is_empty(), "nothing was transcribed");
    // success, read in the same pass as a click on Cancel: the click wins, nothing runs
    let (id, progress) = finished_job(&mut d, None);
    progress.finished.store(false, std::sync::atomic::Ordering::Release);
    ask(&mut d, id, json!({"items": [item]}), epoch);
    d.frames(3);
    assert!(d.app().ui.speech_download.is_some(), "still downloading");
    // the button goes down while it downloads and comes up in the pass the download finishes (kittest's `click` would
    // give each of its events a pass of its own)
    let [x, y, w, h] = d.expect_rect("speechModel.cancel");
    let cancel = egui::pos2((x + w / 2.0) as f32, (y + h / 2.0) as f32);
    let button = |pressed| egui::Event::PointerButton { pos: cancel, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    d.harness.input_mut().events.extend([egui::Event::PointerMoved(cancel), button(true)]);
    d.frames(1);
    assert!(d.app().ui.speech_download.is_some(), "still downloading");
    progress.finished.store(true, std::sync::atomic::Ordering::Release);
    d.harness.input_mut().events.push(button(false));
    d.frames(1);
    assert!(d.app().ui.speech_download.is_none(), "the notice closes");
    assert!(d.app().ui.status.is_empty(), "nothing was started: {}", d.app().ui.status);
    assert!(d.app().session.project.transcripts.is_empty(), "nothing was transcribed");
    // success in the same project: the transcription asked for runs, with the parameters it was pinned to (a model no
    // build has, so it fails fast here instead of really transcribing)
    let pinned = json!({"items": [item], "model": "no-such-model"});
    let expected = d.app().session.execute("transcript.generate", pinned.clone()).unwrap_err().to_string();
    let (id, _) = finished_job(&mut d, None);
    ask(&mut d, id, pinned, epoch);
    d.frames(3);
    assert!(d.app().ui.speech_download.is_none(), "the notice closes");
    assert_eq!(d.app().ui.status, expected, "the pinned transcription ran");
}
