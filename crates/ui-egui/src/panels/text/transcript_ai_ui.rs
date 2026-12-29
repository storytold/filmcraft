//! Local AI Text-Based Editing UI controls inside Text ▸ Transcript:
//! - AI toolbar strip (Retakes, AI Rough Cut, Chapters & Summary, Match Speakers)
//! - Inline speaker rename bar (triggered by clicking any paragraph's speaker heading)
//! - Previewable, single-step undoable drawers for Retake Cleanup, Prompted Rough-Cut Assembly,
//!   and Auto Chapters / Show Notes.

use craft::ui::buttons::Button;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Gap, Pad, Props as _, Scroll, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::runtime::env::Label as UiLabel;
use craft::ui::style::{SurfaceKind, TypeRole};
use craft::ui::text::TextField;
use filmcraft_edit::transcript_ai::{ChapterProposal, RetakeGroup, RoughCutSpan};
use filmcraft_project::ClipId;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::state::TranscriptAiDrawer;

/// Renders the compact AI action strip below the main Transcript toolbar.
pub(super) fn show_ai_strip(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let mut click_retakes = false;
    let mut click_rough_cut = false;
    let mut click_chapters = false;
    let mut click_match_speakers = false;

    Stack::new().fill_width().pad(Pad::Control).show(ui, |ui, _| {
        Row::new().gap(Gap::Item).show(ui, |ui, _| {
            let retakes_lbl = if app.ui.transcript_ai.drawer == TranscriptAiDrawer::Retakes { "Retakes (open)" } else { "Retakes" };
            click_retakes = Button::new(UiLabel::from(retakes_lbl.to_string())).automation_key("text.transcript.ai.retakes").show(ui).clicked();

            let rc_lbl = if app.ui.transcript_ai.drawer == TranscriptAiDrawer::RoughCut { "AI Rough Cut (open)" } else { "AI Rough Cut" };
            click_rough_cut = Button::new(UiLabel::from(rc_lbl.to_string())).automation_key("text.transcript.ai.roughCut").show(ui).clicked();

            let ch_lbl = if app.ui.transcript_ai.drawer == TranscriptAiDrawer::Chapters { "Chapters & Summary (open)" } else { "Chapters & Summary" };
            click_chapters = Button::new(UiLabel::from(ch_lbl.to_string())).automation_key("text.transcript.ai.chapters").show(ui).clicked();

            click_match_speakers = Button::new(UiLabel::from("Match Speakers".to_string()))
                .automation_key("text.transcript.ai.matchSpeakers")
                .show(ui)
                .clicked();
        });
    });

    if click_retakes {
        if app.ui.transcript_ai.drawer == TranscriptAiDrawer::Retakes {
            app.ui.transcript_ai.drawer = TranscriptAiDrawer::None;
        } else {
            app.ui.transcript_ai.drawer = TranscriptAiDrawer::Retakes;
            run_detect_retakes(app);
        }
    }
    if click_rough_cut {
        app.ui.transcript_ai.drawer =
            if app.ui.transcript_ai.drawer == TranscriptAiDrawer::RoughCut { TranscriptAiDrawer::None } else { TranscriptAiDrawer::RoughCut };
    }
    if click_chapters {
        if app.ui.transcript_ai.drawer == TranscriptAiDrawer::Chapters {
            app.ui.transcript_ai.drawer = TranscriptAiDrawer::None;
        } else {
            app.ui.transcript_ai.drawer = TranscriptAiDrawer::Chapters;
            if app.ui.transcript_ai.chapters.is_empty() {
                run_propose_chapters(app);
            }
        }
    }
    if click_match_speakers {
        match app.session.execute("transcript.matchSpeakers", json!({})) {
            Ok(v) => {
                let unified = v["unifiedSpeakers"].as_u64().unwrap_or(0);
                let renamed = v["speakersRenamed"].as_u64().unwrap_or(0);
                app.ui.transcript_ai.last_message = format!("Matched {unified} speaker voice(s) across clips ({renamed} updated).");
            }
            Err(e) => app.ui.transcript_ai.last_message = e.to_string(),
        }
    }
}

/// Inline speaker rename bar shown when the user clicks a paragraph's speaker heading.
pub(super) fn show_speaker_rename_bar(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let Some((old_name, _)) = app.ui.transcript_ai.speaker_rename.clone() else { return };
    let mut apply = false;
    let mut cancel = false;
    Stack::new().fill_width().surface(SurfaceKind::Raised).pad(Pad::Control).gap(Gap::Item).show(ui, |ui, _| {
        Row::new().gap(Gap::Item).show(ui, |ui, _| {
            Text::new(format!("Rename \"{old_name}\" to:")).role(TypeRole::Caption).show(ui);
            if let Some((_, draft)) = &mut app.ui.transcript_ai.speaker_rename {
                TextField::new(UiLabel::from("New speaker name".to_string()), Bind::bound(draft))
                    .placeholder("e.g. Host")
                    .automation_key("text.transcript.speakerRename.input")
                    .show(ui);
            }
            apply = Button::new(UiLabel::from("Rename".to_string())).automation_key("text.transcript.speakerRename.apply").show(ui).clicked();
            cancel = Button::new(UiLabel::from("Cancel".to_string())).automation_key("text.transcript.speakerRename.cancel").show(ui).clicked();
        });
    });
    if apply && let Some((old, draft)) = app.ui.transcript_ai.speaker_rename.take() {
        let trimmed = draft.trim().to_string();
        if !trimmed.is_empty() {
            match app.session.execute("transcript.renameSpeaker", json!({"speaker": old, "name": trimmed})) {
                Ok(_) => app.ui.transcript_ai.last_message = format!("Renamed speaker to \"{trimmed}\"."),
                Err(e) => app.ui.transcript_ai.last_message = e.to_string(),
            }
        }
    } else if cancel {
        app.ui.transcript_ai.speaker_rename = None;
    }
}

/// Renders whichever AI review drawer is currently open (`Retakes`, `RoughCut`, or `Chapters`).
pub(super) fn show_drawer(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    if !app.ui.transcript_ai.last_message.is_empty() {
        let msg = app.ui.transcript_ai.last_message.clone();
        Stack::new().fill_width().pad(Pad::Control).show(ui, |ui, _| {
            Text::new(msg.clone()).role(TypeRole::Caption).shade(Shade::Muted).automation_key("text.transcript.ai.status").show(ui);
        });
    }
    match app.ui.transcript_ai.drawer {
        TranscriptAiDrawer::None => {}
        TranscriptAiDrawer::Retakes => show_retakes_drawer(app, ui),
        TranscriptAiDrawer::RoughCut => show_rough_cut_drawer(app, ui),
        TranscriptAiDrawer::Chapters => show_chapters_drawer(app, ui),
    }
}

fn run_detect_retakes(app: &mut FilmcraftApp) {
    match app.session.execute("transcript.detectRetakes", json!({})) {
        Ok(v) => {
            app.ui.transcript_ai.retake_backend = v["backend"].as_str().unwrap_or("local").to_string();
            app.ui.transcript_ai.retake_saved_secs = v["estimatedSavedSeconds"].as_f64().unwrap_or(0.0);
            app.ui.transcript_ai.retake_groups = parse_retake_groups_json(&v["groups"]);
            app.ui.transcript_ai.last_message = if app.ui.transcript_ai.retake_groups.is_empty() {
                "No repeated takes or false starts detected.".into()
            } else {
                format!(
                    "Found {} retake group(s) (est. {:.1} s removable) via {}.",
                    app.ui.transcript_ai.retake_groups.len(),
                    app.ui.transcript_ai.retake_saved_secs,
                    app.ui.transcript_ai.retake_backend
                )
            };
        }
        Err(e) => app.ui.transcript_ai.last_message = e.to_string(),
    }
}

fn show_retakes_drawer(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let mut rescan = false;
    let mut apply = false;
    let mut close = false;
    Stack::new().fill_width().surface(SurfaceKind::Raised).pad(Pad::Control).gap(Gap::Item).scroll(Scroll::vertical()).show(ui, |ui, _| {
        Row::new().gap(Gap::Item).show(ui, |ui, _| {
            Text::new("Retake Detection & Best-Take Selection").role(TypeRole::Caption).show(ui);
            rescan = Button::new(UiLabel::from("Rescan".to_string())).automation_key("text.transcript.retakes.rescan").show(ui).clicked();
            let has_groups = !app.ui.transcript_ai.retake_groups.is_empty();
            apply = Button::new(UiLabel::from("Remove Rejected Takes".to_string()))
                .enabled(has_groups)
                .automation_key("text.transcript.retakes.apply")
                .show(ui)
                .clicked();
            close = Button::new(UiLabel::from("Close".to_string())).automation_key("text.transcript.retakes.close").show(ui).clicked();
        });
        let words = filmcraft_engine::transcript::sequence_words(&app.session);
        for (gi, g) in app.ui.transcript_ai.retake_groups.iter_mut().enumerate() {
            Text::new(g.label.clone()).role(TypeRole::Caption).show(ui);
            for (ti, take) in g.takes.iter_mut().enumerate() {
                let snippet: String = words
                    .get(take.start_word..=take.end_word.min(words.len().saturating_sub(1)))
                    .map(|sl| sl.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "))
                    .unwrap_or_default();
                let label = format!("Keep Take {}: \"{}\" ({})", ti + 1, snippet, take.note);
                Checkbox::new(Bind::bound(&mut take.keep))
                    .label(label)
                    .automation_key(format!("text.transcript.retakes.g{gi}.t{ti}"))
                    .show(ui);
            }
        }
    });
    if rescan {
        run_detect_retakes(app);
    }
    if apply {
        let groups_json = serde_json::to_value(&app.ui.transcript_ai.retake_groups).unwrap_or(Value::Null);
        match app.session.execute("transcript.applyRetakeCleanup", json!({"groups": groups_json})) {
            Ok(v) => {
                let secs = v["seconds"].as_f64().unwrap_or(0.0);
                let removed = v["removed"].as_u64().unwrap_or(0);
                app.ui.transcript_ai.last_message = format!("Removed {removed} rejected take(s) ({secs:.1} s). Undoable in one step.");
                app.ui.transcript_ai.retake_groups.clear();
            }
            Err(e) => app.ui.transcript_ai.last_message = e.to_string(),
        }
    }
    if close {
        app.ui.transcript_ai.drawer = TranscriptAiDrawer::None;
    }
}

fn show_rough_cut_drawer(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let mut preview = false;
    let mut create = false;
    let mut close = false;
    Stack::new().fill_width().surface(SurfaceKind::Raised).pad(Pad::Control).gap(Gap::Item).scroll(Scroll::vertical()).show(ui, |ui, _| {
        Text::new("Prompted AI Rough-Cut Assembly (creates a new sequence — never overwrites the original)")
            .role(TypeRole::Caption)
            .show(ui);
        Row::new().gap(Gap::Item).show(ui, |ui, _| {
            TextField::new(UiLabel::from("Goal".to_string()), Bind::bound(&mut app.ui.transcript_ai.rough_cut_prompt))
                .placeholder("e.g. Build a 2-minute highlight cut focused on the product launch")
                .automation_key("text.transcript.roughCut.prompt")
                .show(ui);
            TextField::new(UiLabel::from("Target (s)".to_string()), Bind::bound(&mut app.ui.transcript_ai.rough_cut_target_secs))
                .placeholder("120")
                .automation_key("text.transcript.roughCut.targetSeconds")
                .show(ui);
            preview = Button::new(UiLabel::from("Preview Cut".to_string())).automation_key("text.transcript.roughCut.preview").show(ui).clicked();
            close = Button::new(UiLabel::from("Close".to_string())).automation_key("text.transcript.roughCut.close").show(ui).clicked();
        });
        if !app.ui.transcript_ai.rough_cut_spans.is_empty() {
            Row::new().gap(Gap::Item).show(ui, |ui, _| {
                TextField::new(UiLabel::from("New sequence name".to_string()), Bind::bound(&mut app.ui.transcript_ai.rough_cut_name))
                    .placeholder("AI Rough Cut")
                    .automation_key("text.transcript.roughCut.name")
                    .show(ui);
                let label = format!("Create New Sequence ({:.1} s)", app.ui.transcript_ai.rough_cut_total_secs);
                create = Button::new(UiLabel::from(label)).automation_key("text.transcript.roughCut.create").show(ui).clicked();
            });
            for (idx, sp) in app.ui.transcript_ai.rough_cut_spans.iter().enumerate() {
                let (snippet, dur) = app.ui.transcript_ai.rough_cut_snippets.get(idx).cloned().unwrap_or_default();
                Text::new(format!("{}. ({dur:.1} s) {} — \"{}\"", idx + 1, sp.rationale, snippet))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
            }
        }
    });
    if preview {
        let goal = app.ui.transcript_ai.rough_cut_prompt.trim().to_string();
        let target: Option<f64> = app.ui.transcript_ai.rough_cut_target_secs.trim().parse().ok();
        let mut params = json!({"prompt": goal});
        if let Some(t) = target {
            params["targetSeconds"] = json!(t);
        }
        match app.session.execute("transcript.proposeRoughCut", params) {
            Ok(v) => {
                app.ui.transcript_ai.rough_cut_total_secs = v["totalSeconds"].as_f64().unwrap_or(0.0);
                let (spans, snippets) = parse_rough_cut_spans_json(&v["spans"]);
                app.ui.transcript_ai.rough_cut_spans = spans;
                app.ui.transcript_ai.rough_cut_snippets = snippets;
                app.ui.transcript_ai.last_message = format!(
                    "Proposed {} span(s) ({:.1} s total). Review below and click Create New Sequence.",
                    app.ui.transcript_ai.rough_cut_spans.len(),
                    app.ui.transcript_ai.rough_cut_total_secs
                );
            }
            Err(e) => app.ui.transcript_ai.last_message = e.to_string(),
        }
    }
    if create {
        let spans_json = serde_json::to_value(&app.ui.transcript_ai.rough_cut_spans).unwrap_or(Value::Null);
        let mut params = json!({"spans": spans_json});
        if !app.ui.transcript_ai.rough_cut_name.trim().is_empty() {
            params["name"] = json!(app.ui.transcript_ai.rough_cut_name.trim());
        }
        match app.session.execute("transcript.createRoughCut", params) {
            Ok(v) => {
                let name = v["name"].as_str().unwrap_or("AI Rough Cut");
                let secs = v["durationSeconds"].as_f64().unwrap_or(0.0);
                app.ui.transcript_ai.last_message = format!("Created new sequence \"{name}\" ({secs:.1} s). Original sequence untouched.");
                app.ui.transcript_ai.drawer = TranscriptAiDrawer::None;
            }
            Err(e) => app.ui.transcript_ai.last_message = e.to_string(),
        }
    }
    if close {
        app.ui.transcript_ai.drawer = TranscriptAiDrawer::None;
    }
}

fn run_propose_chapters(app: &mut FilmcraftApp) {
    match app.session.execute("transcript.proposeChapters", json!({})) {
        Ok(v) => {
            app.ui.transcript_ai.chapters = parse_chapters_json(&v["chapters"]);
            app.ui.transcript_ai.last_message = format!("Proposed {} chapter marker(s).", app.ui.transcript_ai.chapters.len());
        }
        Err(e) => app.ui.transcript_ai.last_message = e.to_string(),
    }
}

fn show_chapters_drawer(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let mut gen_chapters = false;
    let mut apply_chapters = false;
    let mut gen_summary = false;
    let mut close = false;
    Stack::new().fill_width().surface(SurfaceKind::Raised).pad(Pad::Control).gap(Gap::Item).scroll(Scroll::vertical()).show(ui, |ui, _| {
        Row::new().gap(Gap::Item).show(ui, |ui, _| {
            Text::new("Auto Chapters & Summary").role(TypeRole::Caption).show(ui);
            gen_chapters = Button::new(UiLabel::from("Generate Chapters".to_string()))
                .automation_key("text.transcript.chapters.generate")
                .show(ui)
                .clicked();
            apply_chapters = Button::new(UiLabel::from("Add Chapter Markers".to_string()))
                .enabled(!app.ui.transcript_ai.chapters.is_empty())
                .automation_key("text.transcript.chapters.apply")
                .show(ui)
                .clicked();
            gen_summary = Button::new(UiLabel::from("Generate Summary".to_string()))
                .automation_key("text.transcript.summary.generate")
                .show(ui)
                .clicked();
            close = Button::new(UiLabel::from("Close".to_string())).automation_key("text.transcript.chapters.close").show(ui).clicked();
        });
        for (idx, ch) in app.ui.transcript_ai.chapters.iter_mut().enumerate() {
            Row::new().gap(Gap::Item).show(ui, |ui, _| {
                Text::new(format!("Ch. {}:", idx + 1)).role(TypeRole::Caption).show(ui);
                TextField::new(UiLabel::from(format!("Chapter {} title", idx + 1)), Bind::bound(&mut ch.title))
                    .automation_key(format!("text.transcript.chapters.{idx}.title"))
                    .show(ui);
            });
        }
        if !app.ui.transcript_ai.summary_text.is_empty() {
            Text::new("Editable Summary / Show Notes").role(TypeRole::Caption).show(ui);
            TextField::new(UiLabel::from("Show notes".to_string()), Bind::bound(&mut app.ui.transcript_ai.summary_text))
                .automation_key("text.transcript.summary.text")
                .show(ui);
        }
    });
    if gen_chapters {
        run_propose_chapters(app);
    }
    if apply_chapters {
        let ch_json = serde_json::to_value(&app.ui.transcript_ai.chapters).unwrap_or(Value::Null);
        match app.session.execute("transcript.applyChapters", json!({"chapters": ch_json})) {
            Ok(v) => {
                let added = v["added"].as_u64().unwrap_or(0);
                app.ui.transcript_ai.last_message = format!("Added {added} chapter marker(s) to the sequence.");
            }
            Err(e) => app.ui.transcript_ai.last_message = e.to_string(),
        }
    }
    if gen_summary {
        match app.session.execute("transcript.summarize", json!({})) {
            Ok(v) => {
                app.ui.transcript_ai.summary_headline = v["headline"].as_str().unwrap_or("").to_string();
                app.ui.transcript_ai.summary_text = v["summary"].as_str().unwrap_or("").to_string();
                app.ui.transcript_ai.summary_bullets =
                    v["bullets"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
                app.ui.transcript_ai.last_message = "Generated transcript summary and show notes.".into();
            }
            Err(e) => app.ui.transcript_ai.last_message = e.to_string(),
        }
    }
    if close {
        app.ui.transcript_ai.drawer = TranscriptAiDrawer::None;
    }
}

fn parse_retake_groups_json(v: &Value) -> Vec<RetakeGroup> {
    let Some(arr) = v.as_array() else { return Vec::new() };
    arr.iter()
        .filter_map(|g| serde_json::from_value::<RetakeGroup>(g.clone()).ok())
        .collect()
}

fn parse_rough_cut_spans_json(v: &Value) -> (Vec<RoughCutSpan>, Vec<(String, f64)>) {
    let Some(arr) = v.as_array() else { return (Vec::new(), Vec::new()) };
    let mut spans = Vec::new();
    let mut snippets = Vec::new();
    for item in arr {
        let Some(start_word) = item.get("startWord").and_then(Value::as_u64).map(|x| x as usize) else { continue };
        let Some(end_word) = item.get("endWord").and_then(Value::as_u64).map(|x| x as usize) else { continue };
        let clip = ClipId(item.get("clip").and_then(Value::as_u64).unwrap_or(0));
        let rationale = item.get("rationale").and_then(Value::as_str).unwrap_or("").to_string();
        let text = item.get("text").and_then(Value::as_str).unwrap_or("").to_string();
        let dur = item.get("durationSeconds").and_then(Value::as_f64).unwrap_or(0.0);
        spans.push(RoughCutSpan { clip, start_word, end_word, rationale });
        snippets.push((text, dur));
    }
    (spans, snippets)
}

fn parse_chapters_json(v: &Value) -> Vec<ChapterProposal> {
    let Some(arr) = v.as_array() else { return Vec::new() };
    arr.iter()
        .filter_map(|c| serde_json::from_value::<ChapterProposal>(c.clone()).ok())
        .collect()
}
