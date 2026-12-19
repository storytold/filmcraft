//! Transcript search, selection and editing.

use craft::behavior::fit::FitKeep;
use craft::behavior::{EditEvent, EditPolicy, IconId};
use craft::keymap::CommandRef;
use craft::theme::variant::Tone;
use craft::ui::bars::{Bar, BarItem, BarItems, BarKind};
use craft::ui::contract::Politeness;
use craft::ui::contract::{Bind, Gap, Lazy, Pad, Props as _, Scroll, Show as _, ShowContainer as _};
use craft::ui::display::Progress;
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::Stack;
use craft::ui::notices::{Notice, NoticeAction, NoticeIcon, NoticeLayout};
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::env::Env as UiEnv;
use craft::ui::style::{Span, SurfaceKind, TypeRole};
use craft::ui::text::{RunWord, TextField, WordRange, WordRun, WordState};
use filmcraft_time::{TimeDisplay, format_time};
use serde_json::json;

use crate::FilmcraftApp;
use crate::dock::PanelKind;

/// Whether speech generation is available, including a held availability value.
pub(crate) fn filmcraft_speech_available(app: &FilmcraftApp) -> bool {
    app.holds.speech_available.unwrap_or_else(|| app.session.transcriber.is_some() || filmcraft_engine::transcript::speech_available())
}

/// The transcript selection (`app.ui.transcript_sel`), dropped once another sequence or document is shown: its word
/// indices are the sequence's it was made in, and would pick other words of another.
pub(crate) fn selection(app: &mut FilmcraftApp) -> Option<(usize, usize)> {
    let now = (app.session.document_epoch, app.session.state.active_sequence);
    if app.ui.transcript_sel_of.is_some_and(|of| of != now) {
        app.ui.transcript_sel = None;
    }
    app.ui.transcript_sel_of = Some(now);
    app.ui.transcript_sel
}

/// A transcription running in the background: what it is doing, how far it is, and Cancel. Automation ids:
/// `text.transcribing` (the notice; its label says what it is doing), `text.transcribing.progress`,
/// `text.transcribing.cancel`.
fn transcribing(app: &mut FilmcraftApp, ui: &mut egui::Ui, id: u64) {
    use std::sync::atomic::Ordering;
    let Some(job) = app.session.jobs.iter().find(|j| j.id == id) else { return };
    let (done, total) = (job.progress.done.load(Ordering::Relaxed), job.progress.total.load(Ordering::Relaxed));
    let status = match app.session.transcribe_jobs.iter().find(|pending| pending.job == id).and_then(|pending| pending.stage()) {
        None => tl!("Loading the speech model").to_owned(),
        Some((name, step)) if step == "reading the audio" => tlf!("Reading the audio of {name}", name),
        Some((name, step)) => {
            let action = match step.as_str() {
                "Analysing audio" => tl!("Analysing audio"),
                "Labelling speakers" => tl!("Labelling speakers"),
                "Done" => tl!("Done"),
                "Transcribing" => tl!("Transcribing"),
                other => other,
            };
            if let Some(percent) = step.strip_prefix("Transcribing ").and_then(|s| s.strip_suffix('%')) {
                tlf!("{name}: Transcribing {percent}%", name, percent)
            } else {
                tlf!("{name}: {action}", name, action)
            }
        }
    };
    let speakers = app.session.transcribe_jobs.iter().any(|pending| pending.job == id && pending.label() == "Identify Speakers");
    let stopping = job.progress.cancel.load(Ordering::Relaxed);
    let fraction = if total > 0 { (done as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };
    let shown = Notice::new(Tone::Neutral, status)
        .layout(NoticeLayout::Inline)
        .title(if speakers { tl!("Identifying speakers…") } else { tl!("Transcribing…") })
        // what it is doing changes away from focus: screen readers hear it
        .announce(Politeness::Polite)
        .content(Progress::new(fraction).automation_key("text.transcribing.progress"), |_| {})
        .action(NoticeAction::new(if stopping { tl!("Stopping…") } else { tl!("Cancel") }).enabled(!stopping).part("cancel"))
        .automation_key("text.transcribing")
        .show(ui);
    if shown.action == Some(0) {
        super::run(app, ui, vec![("jobs.cancel".into(), json!({"job": id}))]);
    }
    // the progress moves without input: keep drawing while it runs
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
}

/// Shows the transcript and its editing actions.
pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: egui::Rect) {
    let selected = selection(app);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("text-transcript"));
    if app.session.active_sequence().is_none() {
        crate::panels::empty_state(tl!("Open a sequence to see its transcript")).show(&mut child);
        return;
    }
    // A transcription running in the background, or Transcribe without the speech model asking to download it (G19):
    // the notice stands above the transcript, in place of the invitation to transcribe while there is none
    let running = filmcraft_engine::transcript::running_job(&app.session);
    if running.is_some() || app.ui.speech_download.is_some() {
        Stack::new().pad(Pad::Regular).fill_width().gap(Gap::Item).show(&mut child, |ui, _| {
            if let Some(id) = running {
                transcribing(app, ui, id);
            }
            crate::panels::speech_model::show(app, ui);
        });
        if app.transcript_cache.content(&app.session).words().is_empty() {
            return;
        }
    }
    let content = app.transcript_cache.content(&app.session);
    let words = content.words();
    if words.is_empty() {
        let note = if filmcraft_speech_available(app) {
            tl!("Speech-to-text turns the dialogue into editable text.")
        } else {
            tl!("This build has no speech-to-text; import a transcript with transcript.set.")
        };
        let notice = crate::panels::empty_state(note)
            .icon(NoticeIcon::Custom(IconSpec::svg(IconId::new("captions"))))
            .title(tl!("Transcribe sequence"))
            .action(NoticeAction::command("transcript.generate").part("generate"))
            .automation_key("text.transcript");
        crate::panels::show_feature_empty_state(notice, &mut child);
        return;
    }
    let mut range = selected.filter(|(a, b)| *a < words.len() && *b < words.len()).map(|(anchor, end)| WordRange::new(anchor, end));
    let mut actions = Vec::new();
    Stack::new().fill().show(&mut child, |ui, _| {
        Bar::new(tl!("Transcript"), BarKind::Tool).show(ui, |ui, _| {
            // Select Find Box focuses the shown tab's search field by the Text panel's find key.
            let mut search = TextField::search(tl!("Search transcript"), Bind::bound(&mut app.ui.transcript_search))
                .placeholder(tl!("Search"))
                .automation_key("text.transcript.search");
            if let Some(key) = crate::panels::keyboard::find_key(PanelKind::Text) {
                search = search.doc_key(key);
            }
            search.show(ui);
            let params = range.as_ref().map_or_else(|| json!({}), |r| json!({"from": r.first(), "to": r.last()}));
            let items = [
                ("extract", "transcript.extract", true),
                ("lift", "transcript.lift", true),
                ("removeFillers", "transcript.removeFillers", false),
                ("removePauses", "transcript.removePauses", false),
                ("createCaptions", "transcript.createCaptions", false),
                ("identifySpeakers", "transcript.identifySpeakers", false),
                ("export", "transcript.export", false),
            ]
            .into_iter()
            .map(|(part, command, needs_range)| {
                let command = match part {
                    // in the background, with progress and Cancel above the transcript
                    "identifySpeakers" => CommandRef::with_params(command, json!({"wait": false})),
                    _ => CommandRef::with_params(command, if needs_range { params.clone() } else { json!({}) }),
                };
                // The selection actions stay on the strip beside the search field; the rest may move into "More".
                let keep = if needs_range { FitKeep::Pinned } else { FitKeep::Free };
                BarItem::new(command).keep(keep).automation_key(format!("text.transcript.{part}")).enabled(!needs_range || range.is_some())
            })
            .collect();
            BarItems::new(items).show(ui);
            // One word picked: its spelling can be corrected here (Enter); the timing and speaker stay.
            if let Some(word) = range.as_ref().filter(|r| r.first() == r.last()).and_then(|r| words.get(*r.first())) {
                let bind = Bind::given(word.text.clone()).policy(EditPolicy::OnCommit);
                let out = TextField::new(tl!("Correct word"), bind).submits().select_on_focus().automation_key("text.transcript.correct").show(ui);
                for event in out.events.iter() {
                    if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event
                        && *after != word.text
                    {
                        actions.push((
                            "transcript.correctWord".into(),
                            json!({"item": word.item.0, "index": word.index, "text": after.trim(), "expected": word.text}),
                        ));
                    }
                }
            }
        });
        let highlights = app.transcript_cache.highlights(&app.ui.transcript_search);
        let current = content.word_at(app.session.playhead());
        let rate = app.session.sequence_rate();
        let df = app.session.active_sequence().is_some_and(|seq| seq.settings.drop_frame);
        // The words sit in a sunken well under the toolbar, as production set them apart from the panel.
        Stack::new().fill().surface(SurfaceKind::Sunken).pad(Pad::Control).gap(Gap::Item).scroll(Scroll::vertical()).show(ui, |ui, _| {
            // A paragraph out of view does not run: it keeps the size of its last run, and a paragraph never shown takes
            // an upper estimate from its type roles' line heights and its word count.
            let (heading_line, body_line, body_size) = {
                let type_env = UiEnv::of(ui);
                let type_tokens = &type_env.tokens.typography;
                (type_tokens.get(TypeRole::Caption).line_height, type_tokens.get(TypeRole::Body).line_height, type_tokens.get(TypeRole::Body).size)
            };
            for (pi, paragraph) in content.paragraphs.iter().enumerate() {
                let characters: usize = paragraph.clone().map(|i| words[i].text.chars().count() + 1).sum();
                let lines = (characters as f32 * body_size / ui.available_width().max(body_size)).ceil().max(1.0);
                Lazy::new(pi, heading_line + lines * body_line).show(ui, |ui| {
                    let first = &words[paragraph.start];
                    let heading = format!(
                        "{}  {}",
                        first.speaker.as_deref().unwrap_or(tl!("Speaker")),
                        format_time(first.start, rate, df, TimeDisplay::Timecode, 48_000)
                    );
                    // The speaker line reads muted, not bold, as production drew it.
                    Text::styled(vec![Span::new(heading)])
                        .role(TypeRole::Caption)
                        .shade(Shade::Muted)
                        .automation_key(format!("text.transcript.paragraph.{pi}.heading"))
                        .show(ui);
                    let run: Vec<_> = paragraph
                        .clone()
                        .map(|i| RunWord {
                            key: i,
                            text: words[i].text.clone(),
                            state: if highlights.get(i).copied().unwrap_or(false) { WordState::Match } else { WordState::Normal },
                        })
                        .collect();
                    let out = WordRun::new(tl!("Transcript words"), &run, Bind::bound(&mut range))
                        .current(current)
                        .automation_key(format!("text.transcript.paragraph.{pi}"))
                        // production's word keys, by the word's place in the whole transcript
                        .word_keys("text.transcript.word")
                        .show(ui);
                    match out.edit.value() {
                        Some(Some(picked)) => {
                            app.ui.transcript_sel = Some((picked.anchor, picked.end));
                            actions.push(("transcript.select".into(), json!({"from": picked.first(), "to": picked.last()})));
                        }
                        // The run cleared its range (a click off the words, or Escape): Extract and Lift go with it.
                        Some(None) => app.ui.transcript_sel = None,
                        None => {}
                    }
                });
            }
        });
    });
    super::run(app, ui, actions);
}
