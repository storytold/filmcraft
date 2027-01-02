//! Transcript search, selection and editing.

use craft::behavior::IconId;
use craft::behavior::fit::FitKeep;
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
use craft::ui::runtime::windows::WindowHost;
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

pub(crate) fn has_selection(app: &FilmcraftApp, word_count: usize) -> bool {
    let current = (app.session.document_epoch, app.session.state.active_sequence);
    app.ui.transcript_sel_of == Some(current) && app.ui.transcript_sel.is_some_and(|(a, b)| a < word_count && b < word_count)
}

pub(crate) fn selected_text(app: &mut FilmcraftApp) -> Option<String> {
    let content = app.transcript_cache.content(&app.session);
    if !has_selection(app, content.words().len()) {
        return None;
    }
    let selection = app.ui.transcript_sel?;
    let (a, b) = selection;
    let mut text = String::new();
    for i in a.min(b)..=a.max(b) {
        if i > a.min(b) {
            text.push(if content.paragraphs.iter().any(|p| p.start == i) { '\n' } else { ' ' });
        }
        text.push_str(&content.words()[i].text);
    }
    Some(text)
}

/// Route the Edit commands owned by the Transcript tab; otherwise the engine handles them.
pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str) -> Option<Result<serde_json::Value, String>> {
    if app.engine_call || app.ui.focused != PanelKind::Text || app.ui.text_tab != "Transcript" || ctx.text_edit_focused() {
        return None;
    }
    match id {
        "edit.selectAll" => {
            let count = app.transcript_cache.content(&app.session).words().len();
            if count == 0 {
                return None;
            }
            app.ui.transcript_sel = Some((0, count - 1));
            app.ui.transcript_sel_of = Some((app.session.document_epoch, app.session.state.active_sequence));
            Some(Ok(serde_json::Value::Null))
        }
        "edit.copy" => selected_text(app).map(|text| {
            ctx.copy_text(text);
            Ok(serde_json::Value::Null)
        }),
        _ => None,
    }
}

fn context_menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: egui::Rect, word_count: usize) {
    // The area only anchors the menu: it senses no clicks, so the toolbar and buttons over the transcript keep the
    // pointer, and a right click on a word (read from the input) opens the menu.
    let response = ui.interact(rect, ui.scope_id().with("transcript-context-menu"), egui::Sense::hover());
    let right_clicked = ui.rect_contains_pointer(rect) && ui.input(|input| input.pointer.secondary_clicked());
    let word = if right_clicked { word_at_pointer(ui.ctx(), word_count) } else { None };
    if let Some(index) = word {
        let in_selection = has_selection(app, word_count) && app.ui.transcript_sel.is_some_and(|(a, b)| index >= a.min(b) && index <= a.max(b));
        if !in_selection {
            app.ui.transcript_sel = Some((index, index));
            app.ui.transcript_sel_of = Some((app.session.document_epoch, app.session.state.active_sequence));
        }
    }
    if ui.rect_contains_pointer(rect) && ui.input(|input| input.pointer.primary_clicked() || input.pointer.secondary_clicked()) {
        app.ui.focused = PanelKind::Text;
    }
    let popup = egui::Popup::menu(&response).open_memory(word.map(|_| egui::SetOpenCommand::Bool(true))).at_pointer_fixed();
    let can_copy = has_selection(app, word_count);
    popup.show(|ui| {
        let copy = ui.add_enabled(can_copy, egui::Button::new(tl!("Copy")));
        app.auto.add_response("text.transcript.menu.copy", &copy, "Copy");
        if copy.clicked() {
            if let Some(text) = selected_text(app) {
                ui.ctx().copy_text(text);
            }
            ui.close();
        }
        let select_all = ui.button(tl!("Select All"));
        app.auto.add_response("text.transcript.menu.selectAll", &select_all, "Select All");
        if select_all.clicked() {
            if word_count > 0 {
                app.ui.transcript_sel = Some((0, word_count - 1));
                app.ui.transcript_sel_of = Some((app.session.document_epoch, app.session.state.active_sequence));
            }
            ui.close();
        }
    });
}

/// Find the transcript word under a secondary click using the previous frame's exposed word bounds.
/// WordRun's output exposes the run's edit response, not a per-word secondary-click result.
fn word_at_pointer(ctx: &egui::Context, word_count: usize) -> Option<usize> {
    let pointer = ctx.input(|input| input.pointer.interact_pos())?;
    let tree = WindowHost::of(ctx).access_tree_view(egui::ViewportId::ROOT)?;
    // One pass over the tree: looking each word up walked the whole tree once per word, so a right click on a long
    // transcript took seconds.
    tree.keys().into_iter().find_map(|node| {
        let index = tree.key_of(node)?.strip_prefix("text.transcript.word.")?.parse::<usize>().ok().filter(|i| *i < word_count)?;
        tree.bounds_of(node).filter(|rect| rect.contains(pointer)).map(|_| index)
    })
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
    let stopping = job.progress.cancel.load(Ordering::Relaxed);
    let fraction = if total > 0 { (done as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };
    let shown = Notice::new(Tone::Neutral, status)
        .layout(NoticeLayout::Inline)
        .title(tl!("Transcribing…"))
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
    // The right-click area covers the panel; with no words it would take the pointer from the empty state's
    // Transcribe button.
    if !words.is_empty() {
        context_menu(app, &mut child, rect, words.len());
    }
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
                ("export", "transcript.export", false),
            ]
            .into_iter()
            .map(|(part, command, needs_range)| {
                let command = CommandRef::with_params(command, if needs_range { params.clone() } else { json!({}) });
                // The selection actions stay on the strip beside the search field; the rest may move into "More".
                let keep = if needs_range { FitKeep::Pinned } else { FitKeep::Free };
                BarItem::new(command).keep(keep).automation_key(format!("text.transcript.{part}")).enabled(!needs_range || range.is_some())
            })
            .collect();
            BarItems::new(items).show(ui);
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
