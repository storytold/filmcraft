//! The speech model download (G19): Transcribe without the speech model downloaded asks first,
//! showing the model, its size, where it comes from and its licence, then downloads it in the
//! background (progress, Cancel) and transcribes. Nothing is bundled with FilmCraft; the audio
//! never leaves the computer.
//!
//! Licences are shown as disclosure: every licence the publishers state, each linked to its
//! terms, for the person to read and decide.
//!
//! Automation ids: `speechModel.download`, `speechModel.cancel`, `speechModel.license.<covers>`
//! (`weights`, `files`), `speechModel.progress`, `speechModel.stopping`, `speechModel.ready`.

use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::state::SpeechDownload;

/// Run `command` (a transcription) once the speech model it needs is there: when it is missing,
/// open the download dialog, which runs `command` after the download, and return true. False:
/// nothing to download (run the command now).
pub(crate) fn request(app: &mut FilmcraftApp, command: &str, params: Value) -> bool {
    if !filmcraft_engine::transcript::speech_available() {
        return false;
    }
    // sizes only: loading the model checks every file's SHA-256 anyway, so hashing a model of up
    // to 1 GB here too would only freeze the editor twice
    // the model the command names, else the one Settings names
    let status = match params.get("model").and_then(Value::as_str) {
        Some(id) if app.session.transcriber.is_none() => filmcraft_engine::transcript::model_status(id),
        Some(_) => None,
        None => filmcraft_engine::transcript::selected_model_present(&app.session),
    };
    let Some((m, _, complete)) = status else { return false };
    if complete {
        return false;
    }
    // a download already running keeps its dialog, progress and Cancel
    if app.ui.speech_download.as_ref().is_some_and(|d| d.job.is_some()) {
        app.ui.status = tl!("The speech model is still downloading. Transcribe again when it has finished.").into();
        return true;
    }
    // the clips to transcribe are the ones asked for now, not whatever is selected after the
    // download; nothing to transcribe: let the command say so
    let Some((then_command, mut then_params)) = filmcraft_engine::transcript::pinned_transcription(&app.session, command, &params) else { return false };
    // the model the dialog names, even if Settings changes meanwhile
    // (a null `model` is no model, as above: it would run whatever Settings names by then)
    if then_params.get("model").is_none_or(Value::is_null) {
        then_params["model"] = json!(m.id);
    }
    app.ui.speech_download =
        Some(SpeechDownload { model: m.id.to_string(), then_command, then_params, epoch: app.session.document_epoch, ..Default::default() });
    true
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

/// The download dialog, while one is asked for or running.
pub fn dialog(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(mut d) = app.ui.speech_download.clone() else { return };
    let Some(m) = filmcraft_engine::transcript::find_model(&d.model) else {
        app.ui.speech_download = None;
        return;
    };
    // the running download: how far, and whether it finished
    let job = d.job.and_then(|id| app.session.jobs.iter().find(|j| j.id == id));
    if job.is_none() {
        // the job is gone (cleared from the list): offer Download again instead of waiting forever
        d.job = None;
    }
    let progress = job.map(|j| {
        use std::sync::atomic::Ordering;
        let p = &j.progress;
        // `finished` first (it is stored after the error): a failure is never read as success
        let finished = p.finished.load(Ordering::Acquire);
        let error = p.error.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        (p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed), finished, error, p.cancel.load(Ordering::Relaxed))
    });
    // Escape in this frame closes the dialog even if the download finishes in it too
    let dismissed = crate::widgets::escape_closes(ctx);
    // downloaded: transcribe after this frame's buttons, so a Cancel click in it still wins
    let mut downloaded = false;
    if let Some((_, _, true, error, cancelled)) = &progress {
        d.job = None;
        match error {
            // cancelled, even if the download finished as Cancel or Escape was pressed: nothing
            // more runs
            _ if *cancelled || dismissed => {
                app.ui.speech_download = None;
                return;
            }
            Some(e) => {
                d.error = e.clone();
                d.failed = true;
            }
            None => downloaded = true,
        }
    }
    // a cancelled download of this model still stopping: a second one would write the same files
    // (not the download that just finished, which may still be letting go of its files)
    let stopping = !downloaded && d.job.is_none() && filmcraft_engine::transcript::downloading(m.id);
    // the wait for another download just ended: Download is back, and screen readers hear it
    let waited = std::mem::replace(&mut d.waited, stopping);
    let ready = waited && !stopping && !downloaded;
    if d.job.is_some() || stopping {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }

    let mut start = false;
    let mut cancel = false;
    let mut elems: Vec<(String, egui::Rect, String)> = Vec::new();
    egui::Window::new(tl!("Download Speech Model"))
        .id(egui::Id::unique("speech-model-download"))
        .collapsible(false)
        .resizable(false)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(crate::widgets::dialog_center(ctx))
        .show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.label(tlf!(
                "Transcription runs on this computer with {model}. It needs a one-time download of {size}.",
                model = m.name,
                size = crate::panels::settings::mb(m.size())
            ));
            ui.add_space(4.0);
            ui.label(tl!("The audio is not sent anywhere."));
            ui.add_space(4.0);
            ui.label(tl!("Transcribing a long recording keeps the editor busy until it finishes."));
            ui.add_space(8.0);
            egui::Grid::new("speech-model-facts").num_columns(2).spacing([10.0, 4.0]).show(ui, |ui| {
                ui.label(tl!("Source:"));
                ui.label(format!("{} ({})", m.author, m.source));
                ui.end_row();
                for l in m.licences {
                    ui.label(match l.covers {
                        "weights" => tl!("Weights licence:"),
                        "files" => tl!("Files licence:"),
                        _ => tl!("Licence:"),
                    });
                    let r = ui.hyperlink_to(format!("{} ({})", l.name, l.stated_by), l.url);
                    elems.push((format!("speechModel.license.{}", l.covers), r.rect, l.name.to_string()));
                    ui.end_row();
                }
            });
            ui.add_space(4.0);
            ui.label(egui::RichText::new(tl!("These are the terms each publisher states. Read them before you download.")).color(app.tokens.text_dim));
            ui.add_space(8.0);
            if let Some((done, total, ..)) = &progress {
                let f = if *total > 0 { (*done as f32 / *total as f32).clamp(0.0, 1.0) } else { 0.0 };
                // no total yet: the job is still checking the files already there
                let text = if *total > 0 {
                    format!("{} / {}", crate::panels::settings::mb(*done), crate::panels::settings::mb(*total))
                } else {
                    tl!("Checking…").to_string()
                };
                let bar = ui.add(egui::ProgressBar::new(f).text(text));
                elems.push(("speechModel.progress".into(), bar.rect, format!("{f:.2}")));
            }
            if d.failed {
                // the engine's text names the file and address: keep it for the tooltip
                let r = ui.colored_label(app.tokens.danger, tl!("The download failed. Check your connection and try again.")).on_hover_text(&d.error);
                // it appears away from focus: screen readers announce it
                ui.ctx().accesskit_node_builder(r.id, |node| node.set_live(egui::accesskit::Live::Polite));
            } else if !d.error.is_empty() {
                // a refusal (no downloads in this build, one still stopping): say exactly why
                let r = ui.colored_label(app.tokens.danger, &d.error);
                ui.ctx().accesskit_node_builder(r.id, |node| node.set_live(egui::accesskit::Live::Polite));
            }
            // both appear away from focus (on Cancel, say): screen readers announce them
            if stopping {
                let r = ui.label(egui::RichText::new(tl!("Another download of this model is still running or stopping…")).color(app.tokens.text_dim));
                ui.ctx().accesskit_node_builder(r.id, |node| node.set_live(egui::accesskit::Live::Polite));
                elems.push(("speechModel.stopping".into(), r.rect, "Stopping".into()));
            } else if ready || d.ready {
                let r = ui.label(egui::RichText::new(tl!("The other download has ended. You can download the model now.")).color(app.tokens.text_dim));
                ui.ctx().accesskit_node_builder(r.id, |node| node.set_live(egui::accesskit::Live::Polite));
                elems.push(("speechModel.ready".into(), r.rect, "Ready".into()));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let c = ui.button(tl!("Cancel"));
                elems.push(("speechModel.cancel".into(), c.rect, "Cancel".into()));
                if c.clicked() {
                    cancel = true;
                }
                if d.job.is_none() && !stopping && !downloaded {
                    let label = if d.error.is_empty() { tl!("Download and Transcribe") } else { tl!("Try Again") };
                    let o = ui.add(egui::Button::new(egui::RichText::new(label).color(egui::Color32::WHITE)).fill(app.tokens.accent));
                    elems.push(("speechModel.download".into(), o.rect, label.to_string()));
                    if o.clicked() {
                        start = true;
                    }
                }
            });
        });
    for (id, r, l) in elems {
        app.auto.add(&id, r, &l);
    }
    if cancel || dismissed {
        if let Some(j) = d.job.and_then(|id| app.session.jobs.iter().find(|j| j.id == id)) {
            j.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        // a Download in the same frame as Escape or Cancel starts nothing, nor does a download
        // that finished in it
        app.ui.speech_download = None;
        return;
    }
    if downloaded {
        app.ui.speech_download = None;
        transcribe_after(app, ctx, &d);
        return;
    }
    if ready {
        d.ready = true;
    }
    if start {
        d.error.clear();
        d.failed = false;
        d.ready = false;
        match app.session.execute("transcript.downloadModel", json!({"model": m.id, "wait": false})) {
            // already there (its checksums pass, though the size check before opening this did
            // not count it, e.g. linked files): nothing to wait for
            Ok(r) if r["job"].is_null() && r["installed"] == true => {
                app.ui.speech_download = None;
                transcribe_after(app, ctx, &d);
                return;
            }
            Ok(r) => d.job = r["job"].as_u64(),
            Err(e) => d.error = e.to_string(),
        }
    }
    app.ui.speech_download = Some(d);
}
