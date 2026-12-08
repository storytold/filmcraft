//! The speech model download (G19): Transcribe without the speech model downloaded asks first, in a notice in the Text
//! panel's Transcript tab that names the model, its size, where it comes from and its licences; then it downloads the
//! model in the background (progress, Cancel) and transcribes. Nothing is bundled with FilmCraft; the audio never
//! leaves the computer.
//!
//! Licences are shown as disclosure: every licence the publishers state, each linked to its terms, for the person to
//! read and decide.
//!
//! The notice records what was pressed; [`poll`] runs after the panels in every pass, also with the panel hidden, and
//! acts on it: a Cancel pressed in the pass a download finishes wins, and nothing more runs.
//!
//! Automation ids: `speechModel` (the notice; its label says the state), `speechModel.download`,
//! `speechModel.cancel`, `speechModel.license.<covers>` (`weights`, `files`), `speechModel.progress`.

use std::sync::atomic::Ordering;

use craft::theme::variant::Tone;
use craft::ui::buttons::Link;
use craft::ui::contract::{Politeness, Props as _, Show as _};
use craft::ui::display::{Progress, Shade, Text};
use craft::ui::notices::{Notice, NoticeAction, NoticeLayout};
use craft::ui::style::TypeRole;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::state::SpeechDownload;

/// Run `command` (a transcription) once the speech model it needs is there: when it is missing, ask to download it in
/// the Transcript tab, which runs `command` after the download, and return true. False: nothing to download (run the
/// command now).
pub(crate) fn request(app: &mut FilmcraftApp, command: &str, params: Value) -> bool {
    if !filmcraft_engine::transcript::speech_available() {
        return false;
    }
    // sizes only: loading the model checks every file's SHA-256 anyway, so hashing a model of up to 1 GB here too would
    // only freeze the editor twice; the model the command names, else the one Settings names
    let status = match params.get("model").and_then(Value::as_str) {
        Some(id) if app.session.transcriber.is_none() => filmcraft_engine::transcript::model_status(id),
        Some(_) => None,
        None => filmcraft_engine::transcript::selected_model_present(&app.session),
    };
    let Some((m, _, complete)) = status else { return false };
    if complete {
        return false;
    }
    // a download already running keeps its notice, progress and Cancel
    if app.ui.speech_download.as_ref().is_some_and(|d| d.job.is_some()) {
        app.ui.status = tl!("The speech model is still downloading. Transcribe again when it has finished.").into();
        show_tab(app);
        return true;
    }
    // the clips to transcribe are the ones asked for now, not whatever is selected after the download; nothing to
    // transcribe: let the command say so
    let Some((then_command, mut then_params)) = filmcraft_engine::transcript::pinned_transcription(&app.session, command, &params) else { return false };
    // the model the notice names, even if Settings changes meanwhile (a null `model` is no model, as above: it would run
    // whatever Settings names by then)
    if then_params.get("model").is_none_or(Value::is_null) {
        then_params["model"] = json!(m.id);
    }
    app.ui.speech_download =
        Some(SpeechDownload { model: m.id.to_string(), then_command, then_params, epoch: app.session.document_epoch, ..Default::default() });
    show_tab(app);
    true
}

/// Brings the Transcript tab forward, where the notice shows.
fn show_tab(app: &mut FilmcraftApp) {
    app.ui.text_tab = "Transcript".into();
    app.show_panel(crate::dock::PanelKind::Text);
}

/// `transcript.generate` from the interface (the Transcript tab's Transcribe, a menu or a shortcut) without the speech
/// model: asks to download it first. From `engine.execute` the command goes on to the engine, which says the model is
/// missing.
pub(crate) fn route(app: &mut FilmcraftApp, id: &str, params: &Value, menu: bool) -> Option<Result<Value, String>> {
    if !menu || id != "transcript.generate" || !request(app, id, params.clone()) {
        return None;
    }
    let model = app.ui.speech_download.as_ref().map(|d| d.model.clone());
    Some(Ok(json!({"dialog": "speechModel", "model": model})))
}

/// Run the transcription the download was for, unless another project was opened meanwhile.
fn transcribe_after(app: &mut FilmcraftApp, ctx: &egui::Context, d: &SpeechDownload) {
    if d.epoch != app.session.document_epoch {
        app.ui.status = tl!("The speech model is downloaded. Another project was opened meanwhile, so nothing was transcribed.").into();
        return;
    }
    if let Err(e) = crate::menus::invoke(app, ctx, &d.then_command, d.then_params.clone()) {
        app.ui.status = e;
    }
}

/// The download's progress, after the panels in every pass: stops it on Cancel, starts it on Download, and transcribes
/// once it has finished.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(mut d) = app.ui.speech_download.take() else { return };
    let Some(m) = filmcraft_engine::transcript::find_model(&d.model) else { return };
    let job = d.job.and_then(|id| app.session.jobs.iter().find(|j| j.id == id));
    if d.cancel {
        // a Download in the same pass as Cancel starts nothing, nor does a download that finished in it
        if let Some(j) = job {
            j.progress.cancel.store(true, Ordering::Relaxed);
        }
        return;
    }
    // `finished` first (it is stored after the error): a failure is never read as success
    let outcome = job.map(|j| {
        let p = &j.progress;
        let finished = p.finished.load(Ordering::Acquire);
        (finished, p.error.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone(), p.cancel.load(Ordering::Relaxed))
    });
    if outcome.is_none() {
        // the job is gone (cleared from the list): offer Download again instead of waiting forever
        d.job = None;
    }
    if let Some((true, error, cancelled)) = outcome {
        d.job = None;
        match error {
            // cancelled, even if the download finished as Cancel was pressed: nothing more runs
            _ if cancelled => return,
            Some(e) => {
                d.error = e;
                d.failed = true;
            }
            None => {
                transcribe_after(app, ctx, &d);
                return;
            }
        }
    }
    // a cancelled download of this model still stopping: a second one would write the same files
    let stopping = d.job.is_none() && filmcraft_engine::transcript::downloading(m.id);
    // the wait for another download just ended: Download is back, and the notice says so
    if std::mem::replace(&mut d.waited, stopping) && !stopping {
        d.ready = true;
    }
    if std::mem::take(&mut d.start) && d.job.is_none() && !stopping {
        d.error.clear();
        d.failed = false;
        d.ready = false;
        match app.session.execute("transcript.downloadModel", json!({"model": m.id, "wait": false})) {
            // already there (its checksums pass, though the size check before asking did not count it, e.g. linked
            // files): nothing to wait for
            Ok(r) if r["job"].is_null() && r["installed"] == true => {
                transcribe_after(app, ctx, &d);
                return;
            }
            Ok(r) => d.job = r["job"].as_u64(),
            Err(e) => d.error = e.to_string(),
        }
    }
    if d.job.is_some() || stopping {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    app.ui.speech_download = Some(d);
}

/// The notice, while a download is asked for or running: the model's facts and licences with Download, or the
/// download's progress with Cancel. What is pressed is left for [`poll`].
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let Some(d) = app.ui.speech_download.as_ref() else { return };
    let Some(m) = filmcraft_engine::transcript::find_model(&d.model) else { return };
    let mb = crate::panels::settings::mb;
    let progress = d
        .job
        .and_then(|id| app.session.jobs.iter().find(|j| j.id == id))
        .map(|j| (j.progress.done.load(Ordering::Relaxed), j.progress.total.load(Ordering::Relaxed)));
    let mut pressed = None;
    if let Some((done, total)) = progress {
        // no total yet: the job is still checking the files already there
        let (fraction, message) = if total > 0 {
            ((done as f32 / total as f32).clamp(0.0, 1.0), tlf!("Downloading {model}: {done} of {total}", model = m.name, done = mb(done), total = mb(total)))
        } else {
            (0.0, tlf!("Downloading {model}: checking the files already here…", model = m.name))
        };
        let shown = Notice::new(Tone::Neutral, message)
            .layout(NoticeLayout::Inline)
            .content(Progress::new(fraction).automation_key("speechModel.progress"), |_| {})
            .action(NoticeAction::new(tl!("Cancel")).part("cancel"))
            .automation_key("speechModel")
            .show(ui);
        if shown.action == Some(0) {
            pressed = Some(false);
        }
    } else {
        let stopping = filmcraft_engine::transcript::downloading(m.id);
        let ready = d.ready || (d.waited && !stopping);
        // the line that changes says the state: it is announced when it does
        let (tone, message) = if stopping {
            (Tone::Neutral, tl!("Another download of this model is still running or stopping…").to_string())
        } else if d.failed {
            (Tone::Bad, tl!("The download failed. Check your connection and try again.").to_string())
        } else if !d.error.is_empty() {
            // a refusal (no downloads in this build): say exactly why
            (Tone::Bad, d.error.clone())
        } else if ready {
            (Tone::Neutral, tl!("The other download has ended. You can download the model now.").to_string())
        } else {
            (Tone::Neutral, tl!("Transcription runs on this computer; the audio is not sent anywhere.").to_string())
        };
        let mut lines = vec![tlf!("Source: {author} ({source})", author = m.author, source = m.source)];
        lines.push(tl!("Transcribing a long recording keeps the editor busy until it finishes.").to_string());
        if d.failed {
            // the engine's text names the file and address
            lines.push(d.error.clone());
        }
        let opened = std::cell::Cell::new(None);
        let mut notice = Notice::new(tone, message)
            .layout(NoticeLayout::Inline)
            .title(tlf!("Download {model} ({size}) to transcribe", model = m.name, size = mb(m.size())))
            .announce(Politeness::Polite)
            .lines(lines);
        for l in filmcraft_engine::speech_models::licences(m) {
            let prefix = match l.covers {
                "weights" => tl!("Weights licence: "),
                "files" => tl!("Files licence: "),
                _ => tl!("Licence: "),
            };
            let link = Link::new(format!("{} ({})", l.name, l.stated_by))
                .url(l.url)
                .in_sentence(prefix, "")
                .automation_key(format!("speechModel.license.{}", l.covers));
            let opened = &opened;
            notice = notice.content(link, move |out| {
                if out.clicked() {
                    opened.set(Some(l.url));
                }
            });
        }
        notice = notice.content(
            Text::new(tl!("These are the terms each publisher states. Read them before you download.")).role(TypeRole::Caption).shade(Shade::Muted),
            |_| {},
        );
        // Download waits while another download of the model still runs or stops
        let offer = !stopping;
        if offer {
            let label = if d.error.is_empty() { tl!("Download and Transcribe") } else { tl!("Try Again") };
            notice = notice.action(NoticeAction::new(label).part("download"));
        }
        let shown = notice.action(NoticeAction::new(tl!("Cancel")).part("cancel")).automation_key("speechModel").show(ui);
        pressed = match (shown.action, offer) {
            (Some(0), true) => Some(true),
            (Some(_), _) => Some(false),
            (None, _) => None,
        };
        if let Some(url) = opened.get() {
            crate::links::open(app, ui.ctx(), url);
        }
    }
    if let (Some(start), Some(d)) = (pressed, app.ui.speech_download.as_mut()) {
        if start {
            d.start = true;
        } else {
            d.cancel = true;
        }
    }
}
