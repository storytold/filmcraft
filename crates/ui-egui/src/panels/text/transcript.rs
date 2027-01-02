//! Transcript search, selection and editing.

use craft::behavior::IconId;
use craft::behavior::fit::FitKeep;
use craft::keymap::CommandRef;
use craft::theme::variant::Tone;
use craft::ui::bars::{Bar, BarItem, BarItems, BarKind};
use craft::ui::buttons::IconButton;
use craft::ui::contract::{Bind, Gap, Lazy, Pad, Props as _, Scroll, Show as _, ShowContainer as _};
use craft::ui::contract::{Politeness, announce};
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
    // Previous (true) or Next (false) asked for in this pass, by its button or Enter in the search field
    let mut step: Option<bool> = None;
    // a request made in another transcript (a replaced or edited one) would scroll to an unrelated paragraph
    let shown_in = std::sync::Arc::downgrade(&content);
    let reveal = app.ui.transcript_reveal.as_ref().filter(|(asked_in, ..)| asked_in.ptr_eq(&shown_in)).map(|(_, word, passes)| (*word, *passes));
    if reveal.is_none() {
        app.ui.transcript_reveal = None;
    }
    // The glide aims by the heights of the paragraphs it has drawn and estimates for the rest, so it can stop short of a
    // paragraph far out of view. Asked again each `REAIM_PASSES` passes (asking every pass would restart the glide),
    // each time aiming by what the last glide drew, until that paragraph is drawn (at most `REVEAL_PASSES`); then it
    // scrolls to where the paragraph really is.
    let mut reveal_again = None;
    let mut reveal_reached = false;
    Stack::new().fill().show(&mut child, |ui, _| {
        Bar::new(tl!("Transcript"), BarKind::Tool).show(ui, |ui, _| {
            // Select Find Box focuses the shown tab's search field by the Text panel's find key.
            let mut search = TextField::search(tl!("Search transcript"), Bind::bound(&mut app.ui.transcript_search))
                .placeholder(tl!("Search"))
                .automation_key("text.transcript.search");
            if let Some(key) = crate::panels::keyboard::find_key(PanelKind::Text) {
                search = search.doc_key(key);
            }
            if search.show(ui).submitted {
                step = Some(false);
            }
            // Previous and Next step the playhead through the matches; the place shows once a step landed.
            if !app.ui.transcript_search.trim().is_empty() {
                let highlights = app.transcript_cache.highlights(&app.ui.transcript_search);
                let any = highlights.iter().any(|hit| *hit);
                if let Some((_, index, count, _)) = app.ui.transcript_find.as_ref().filter(|(found_in, ..)| std::sync::Arc::ptr_eq(found_in, &highlights)) {
                    Text::new(tlf!("{index} of {count}", index = index + 1, count = count))
                        .shade(Shade::Muted)
                        .automation_key("text.transcript.search.place")
                        .show(ui);
                } else if !any {
                    Text::new(tl!("No matches")).shade(Shade::Muted).automation_key("text.transcript.search.place").show(ui);
                }
                for (backward, icon, label, part) in
                    [(true, "chevron_up", tl!("Previous match"), "previous"), (false, "chevron_down", tl!("Next match"), "next")]
                {
                    let button = IconButton::new(IconSpec::svg(IconId::new(icon)))
                        .label(label)
                        .tooltip(label)
                        .enabled(any)
                        .automation_key(format!("text.transcript.search.{part}"))
                        .show(ui);
                    if button.clicked() {
                        step = Some(backward);
                    }
                }
            }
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
                let jumped = reveal.filter(|(word, _)| paragraph.contains(word));
                let ran = Lazy::new(pi, heading_line + lines * body_line).reveal(jumped.is_some_and(|(_, passes)| passes % REAIM_PASSES == 0)).show(ui, |ui| {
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
                    // drawn now, it can be scrolled to by where it really is
                    if jumped.is_some() {
                        ui.scroll_to_rect(ui.min_rect(), Some(egui::Align::TOP));
                    }
                });
                if let Some((word, passes)) = jumped {
                    reveal_reached = true;
                    // once drawn, a few more passes snap to it while the paragraphs around it settle their heights
                    let left = if ran.is_some() { passes.min(SETTLE_PASSES) } else { passes };
                    reveal_again = left.checked_sub(1).map(|left| (word, left));
                }
            }
        });
    });
    // a pass that skipped the words (one only measuring the panel) leaves the request for the next
    if reveal_reached {
        app.ui.transcript_reveal = reveal_again.map(|(word, passes)| (shown_in.clone(), word, passes));
        if reveal_again.is_some() {
            ui.ctx().request_repaint();
        }
    }
    super::run(app, ui, actions);
    if let Some(backward) = step {
        find(app, ui, backward);
    }
}

/// How many passes after a jump wait for the match's paragraph to be drawn, about two seconds.
const REVEAL_PASSES: u8 = 120;
/// How many passes keep snapping to a match's paragraph once it is drawn.
const SETTLE_PASSES: u8 = 8;
/// How many passes a glide toward a match runs before it is aimed again; `REVEAL_PASSES` is a multiple of it, so the
/// first pass after a jump aims.
const REAIM_PASSES: u8 = 30;

/// Moves the playhead to the previous or next match of the search text (`transcript.findNext`), keeps its place
/// for the toolbar and scrolls its paragraph into view on the next pass.
fn find(app: &mut FilmcraftApp, ui: &egui::Ui, backward: bool) {
    let query = app.ui.transcript_search.clone();
    // The first Next of a new search text takes a match right under the playhead. An edit makes new highlights too,
    // but the search goes on: the match under the playhead was shown already.
    let fresh = !app.ui.transcript_find.as_ref().is_some_and(|(.., searched)| *searched == query);
    let mut params = json!({"query": query, "backward": backward, "atPlayhead": fresh && !backward});
    // A kept place steps from the match shown, so matches on the same frame are each reached.
    let highlights = app.transcript_cache.highlights(&query);
    if let Some((_, index, ..)) = app.ui.transcript_find.as_ref().filter(|(found_in, ..)| std::sync::Arc::ptr_eq(found_in, &highlights)) {
        params["current"] = json!(index);
    }
    match crate::menus::invoke(app, ui.ctx(), "transcript.findNext", params) {
        Ok(found) => {
            let place = |key: &str| found.get(key).and_then(serde_json::Value::as_u64).and_then(|n| usize::try_from(n).ok());
            if let (Some(index), Some(count)) = (place("index"), place("count")) {
                app.ui.transcript_find = Some((app.transcript_cache.highlights(&query), index, count, query.clone()));
                // the place changes away from the focused field or button: screen readers hear it once per step
                announce(ui.ctx(), tlf!("{index} of {count}", index = index + 1, count = count), Politeness::Polite);
            }
            let asked_in = std::sync::Arc::downgrade(&app.transcript_cache.content(&app.session));
            app.ui.transcript_reveal = place("from").map(|word| (asked_in, word, REVEAL_PASSES));
            ui.ctx().request_repaint();
        }
        Err(e) => {
            app.ui.transcript_find = None;
            announce(ui.ctx(), e.clone(), Politeness::Polite);
            app.ui.status = e;
        }
    }
}
