//! Local AI panel: caption translation and transcript summary by a language model on this computer
//! (Ollama; Qwen by default). The panel only runs commands: `ai.status`, `ai.translateCaptions` and
//! `ai.summarizeTranscript`. A request first runs as a background job (`"background": true`) so the
//! editor stays usable; when the job is done the same command runs again and applies the cached
//! answer.
//!
//! The panel also removes noise from the selected clip's audio (`audio.denoise`, the RNNoise
//! network run by FFmpeg on this computer): the cleaned audio is added on a new track.
//!
//! Automation ids: `ai.check`, `ai.language`, `ai.translate`, `ai.summarize`, `ai.result`, `ai.denoise`.

use egui::{Rect, vec2};
use serde_json::{Value, json};

use crate::FilmcraftApp;

/// What the panel is waiting for.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    /// The engine command to run again once the job has filled the cache.
    pub cmd: &'static str,
    pub params: Value,
    pub job: u64,
}

#[derive(Clone, Debug, Default)]
pub struct AiDraft {
    /// Target language for translation ("French", "es", "Japanese"…).
    pub language: String,
    pub pending: Option<Pending>,
    /// The last `ai.status` answer.
    pub status: Option<Value>,
    /// The last summary: text, topics, model.
    pub summary: Option<(String, Vec<String>, String)>,
    /// A one-line message about the last action (also an error).
    pub message: String,
}

/// State of job `id`: `None` while running, else its result.
fn job_outcome(app: &FilmcraftApp, id: u64) -> Option<Result<(), String>> {
    use std::sync::atomic::Ordering;
    let Some(j) = app.session.jobs.iter().find(|j| j.id == id) else { return Some(Err("the job disappeared".into())) };
    if !j.progress.finished.load(Ordering::Relaxed) {
        return None;
    }
    Some(match &*j.result.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
        Some(Ok(_)) => Ok(()),
        Some(Err(e)) => Err(e.clone()),
        None => Err("the job stopped".into()),
    })
}

/// Start `cmd` as a background job and remember to finish it.
fn start(app: &mut FilmcraftApp, cmd: &'static str, mut params: Value) {
    params["background"] = json!(true);
    match app.session.execute(cmd, params.clone()) {
        Ok(r) => match r["job"].as_u64() {
            Some(job) => {
                app.ui.ai.pending = Some(Pending { cmd, params, job });
                app.ui.ai.message = tl!("Waiting for the local model…").to_string();
            }
            None => finish(app, cmd, r),
        },
        Err(e) => app.ui.ai.message = e.to_string(),
    }
}

/// Use the answer of a finished `ai.*` command.
fn finish(app: &mut FilmcraftApp, cmd: &str, r: Value) {
    if cmd == "audio.denoise" {
        app.ui.ai.message = tl!("Cleaned audio added on a new track; the original is switched off.").to_string();
    } else if cmd == "ai.translateCaptions" {
        app.ui.ai.message = tlf!("Added {n} translated captions", n = r["captions"].as_u64().unwrap_or(0));
    } else if let Some(summary) = r["summary"].as_str() {
        let topics = r["topics"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default();
        app.ui.ai.summary = Some((summary.to_string(), topics, r["model"].as_str().unwrap_or("").to_string()));
        app.ui.ai.message = tl!("Summary ready").to_string();
    }
}

/// Finish the pending request when its job is done.
fn poll(app: &mut FilmcraftApp) {
    let Some(p) = app.ui.ai.pending.clone() else { return };
    match job_outcome(app, p.job) {
        None => {}
        Some(Ok(())) => {
            app.ui.ai.pending = None;
            match app.session.execute(p.cmd, p.params) {
                Ok(r) => finish(app, p.cmd, r),
                Err(e) => app.ui.ai.message = e.to_string(),
            }
        }
        Some(Err(e)) => {
            app.ui.ai.pending = None;
            app.ui.ai.message = e;
        }
    }
}

fn heading(ui: &mut egui::Ui, text: &str, t: &crate::theme::Tokens) {
    ui.add_space(6.0);
    ui.label(egui::RichText::new(text).color(t.text).size(12.5).strong());
    ui.add_space(2.0);
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    poll(app);
    let t = app.tokens;
    ui.painter().rect_filled(rect, 0.0, t.panel_bg);
    let busy = app.ui.ai.pending.is_some();
    if busy {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    let can_translate = !busy && app.session.is_enabled("ai.translateCaptions");
    let can_summarize = !busy && app.session.is_enabled("ai.summarizeTranscript");
    let progress = app
        .ui
        .ai
        .pending
        .as_ref()
        .and_then(|p| app.session.jobs.iter().find(|j| j.id == p.job))
        .map(|j| j.progress.status.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone());

    let can_denoise = !busy && app.session.is_enabled("audio.denoise");
    let denoise_ready = filmcraft_engine::audio_denoise::model_installed();
    let mut denoise = false;
    let mut check = false;
    let mut translate = false;
    let mut summarize = false;
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(10.0, 6.0))).id_salt("local-ai-body"));
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut child, |ui| {
        ui.set_max_width(ui.available_width() - 6.0);
        let d = &mut app.ui.ai;

        heading(ui, tl!("Model"), &t);
        let line = match &d.status {
            None => tl!("Not checked yet. Local AI uses Ollama on this computer.").to_string(),
            Some(s) if s["available"] == json!(true) => tlf!("Ready: {model}", model = s["model"].as_str().unwrap_or("")),
            Some(s) => s["error"]
                .as_str()
                .map(str::to_string)
                .or_else(|| s["hint"].as_str().map(|h| tlf!("No model installed. Run: {cmd}", cmd = h)))
                .unwrap_or_default(),
        };
        ui.label(egui::RichText::new(line).color(t.text_dim).size(11.5));
        let b = ui.button(tl!("Check Ollama"));
        app.auto.add_response("ai.check", &b, tl!("Check Ollama"));
        check = b.clicked();

        heading(ui, tl!("Translate captions"), &t);
        ui.label(egui::RichText::new(tl!("Adds a translated copy of the first caption track. The original is kept.")).color(t.text_dim).size(11.5));
        let e = ui.add(egui::TextEdit::singleline(&mut d.language).hint_text(tl!("Language, for example French or es")).desired_width(f32::INFINITY));
        app.auto.add_response("ai.language", &e, tl!("Target language"));
        let b = ui.add_enabled(can_translate && !d.language.trim().is_empty(), egui::Button::new(tl!("Translate captions")));
        app.auto.add_response("ai.translate", &b, tl!("Translate captions"));
        translate = b.clicked();

        heading(ui, tl!("Summarize transcript"), &t);
        let b = ui.add_enabled(can_summarize, egui::Button::new(tl!("Summarize transcript")));
        app.auto.add_response("ai.summarize", &b, tl!("Summarize transcript"));
        summarize = b.clicked();

        heading(ui, tl!("Remove noise from audio"), &t);
        ui.label(
            egui::RichText::new(tl!(
                "Cleans the selected clip's audio with a neural noise filter. The cleaned audio is added on a new track and the original is switched off."
            ))
            .color(t.text_dim)
            .size(11.5),
        );
        if !denoise_ready {
            ui.label(egui::RichText::new(tl!("The noise model is not installed. See docs/audio-denoise.md.")).color(t.text_dim).size(11.5));
        }
        let b = ui.add_enabled(can_denoise && denoise_ready, egui::Button::new(tl!("Remove noise")));
        app.auto.add_response("ai.denoise", &b, tl!("Remove noise"));
        denoise = b.clicked();

        if let Some(p) = &progress {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(egui::RichText::new(p).color(t.text_dim).size(11.5));
            });
        }
        if !d.message.is_empty() {
            ui.add_space(6.0);
            ui.label(egui::RichText::new(&d.message).color(t.text).size(11.5));
        }
        if let Some((text, topics, model)) = &d.summary {
            heading(ui, tl!("Summary"), &t);
            let r = ui.label(egui::RichText::new(text).color(t.text).size(12.0));
            if !topics.is_empty() {
                ui.label(egui::RichText::new(topics.join(" · ")).color(t.text_dim).size(11.5));
            }
            ui.label(egui::RichText::new(tlf!("Model: {model}", model = model.as_str())).color(t.text_dim).size(10.5));
            app.auto.add_response("ai.result", &r, text);
        }
    });

    if check {
        app.ui.ai.status = app.session.execute("ai.status", json!({})).ok();
        app.ui.ai.message.clear();
    }
    if translate {
        let to = app.ui.ai.language.trim().to_string();
        start(app, "ai.translateCaptions", json!({"to": to}));
    }
    if denoise {
        start(app, "audio.denoise", json!({}));
    }
    if summarize {
        start(app, "ai.summarizeTranscript", json!({}));
    }
}
