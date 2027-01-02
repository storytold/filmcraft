//! Help's practice script (#5364): an editable screenplay that answers the getting-started questions, kept in a
//! private editing session for the current visit. Its example takes play in a private Source monitor, so practice
//! edits, marks and transport never edit, save or play the user's project.

use filmcraft_engine::Session;
use filmcraft_media::{DemoScene, Generator, generators::GeneratorSource};
use filmcraft_project::{BinEntry, Label, MediaRef, Project, ScriptElement, ScriptLine, ScriptLineId};
use filmcraft_time::Tick;
use std::sync::Weak;

use super::{Arc, FilmcraftApp, ItemId, ItemKind, ScriptDocument, Value, json};
use crate::dock::PanelKind;

const DIALOGUE_COLUMNS: usize = 35;

/// The getting-started steps, each its key, heading, the question USER asks in the practice script and the answer:
/// the help popover's guide and Help's screenplay say the same steps.
pub(super) fn guide_steps() -> [(&'static str, &'static str, &'static str, &'static str); 4] {
    [
        (
            "import",
            tl!("Step #1: Import a script"),
            tl!("How do I get my script in?"),
            tl!("Choose “Import” and open a UTF-8 plain-text file. Or choose “Blank” and paste script text inside."),
        ),
        (
            "clips",
            tl!("Step #2: Add clips"),
            tl!("How do I add a take?"),
            tl!("Select the rows the take covers. Drag a clip or group from the Project panel onto that selection."),
        ),
        (
            "candles",
            tl!("Step #3: Follow candles"),
            tl!("What’s the vertical line?"),
            tl!(
                "That’s the candle. It shows which rows the take covers. Double-click the candle or its thumbnail to open the take in Source. Press Space to play."
            ),
        ),
        (
            "marks",
            tl!("Step #4: Add marks"),
            tl!("How do I get back to a line?"),
            tl!("Select the candle row, find the frame in Source, and click “Add script mark”. Click the mark to cue Source half a second early by default."),
        ),
    ]
}

/// The private session has the regular engine undo stack and no autosave or file path.
pub(crate) struct Practice {
    session: Session,
    item: ItemId,
    sources: Weak<Project>,
    examples: Arc<Project>,
    preview: Option<Box<FilmcraftApp>>,
}

impl Practice {
    fn new(live: &Session) -> Result<Self, String> {
        let (doc, passages) = help_document()?;
        let mut session = Session::new(live.services.clone());
        session.media = live.media.clone();
        let mut examples = Project::new(tl!("Help"));
        // Private preview IDs sit outside the range of any valid saved project.
        let mut example_sources = Vec::new();
        for (index, scene) in DemoScene::ALL.into_iter().enumerate() {
            examples.next_id = Project::MAX_NEXT_ID + 1 + index as u64;
            let existing = live.project.items.values().find(|item| {
                item.as_media().is_some_and(|clip| !clip.offline && clip.info.video.is_some() && clip.media == MediaRef::Generator(Generator::Demo(scene)))
            });
            let source = if let Some(item) = existing {
                Arc::make_mut(&mut session.project).items.insert(item.id, item.clone());
                item.id
            } else {
                filmcraft_engine::demo::add_generator(&mut examples, &session.media, GeneratorSource::demo(scene), scene.file_name(), Label::Iris, None)
            };
            example_sources.push((scene, source));
        }
        // Opening Help only needs its example sources. The other project items are copied on the first practice edit.
        let project = Arc::make_mut(&mut session.project);
        project.next_id = live.project.next_id;
        project.items.extend(examples.items.clone());
        let item = project.add_item(tl!("Help"), Label::Blue, ItemKind::Script(Arc::new(doc)), None);
        let mut sources = example_sources.into_iter();
        let final_exchange = passages.last().ok_or(tl!("Help script unavailable"))?;
        for (index, exchange) in passages.iter().enumerate() {
            let mut slate = None;
            // Compare two readings of the introduction, then give each numbered step its own setup.
            for (scene, source) in sources.by_ref().take(if index == 0 { 2 } else { 1 }) {
                exchange.stage(&mut session, item, scene, source, &mut slate, final_exchange)?;
            }
        }
        session.history.clear();
        Ok(Self { session, item, sources: Weak::new(), examples: Arc::new(examples), preview: None })
    }

    fn doc(&self) -> Option<&Arc<ScriptDocument>> {
        match &self.session.project.item(self.item)?.kind {
            ItemKind::Script(doc) => Some(doc),
            _ => None,
        }
    }

    fn install(session: &mut Session, live: &Session, examples: &Project, doc: Arc<ScriptDocument>) -> ItemId {
        // Keep the current sources available to ordinary take, cue, and relink commands.
        // Help is the only script in this snapshot, including for batch rebind.
        let mut project = Project::new(tl!("Help"));
        project.next_id = live.project.next_id;
        for item in live.project.items.values().filter(|item| item.as_script().is_none()) {
            project.root.children.push(BinEntry::Item(item.id));
            project.items.insert(item.id, item.clone());
        }
        project.items.extend(examples.items.iter().map(|(id, item)| (*id, item.clone())));
        let item = project.add_item(tl!("Help"), Label::Blue, ItemKind::Script(doc), None);
        session.project = Arc::new(project);
        item
    }
}

/// Author each speech as individually markable screenplay lines. Resizing and changing the viewer font can soft-wrap
/// these lines without moving their marks.
fn speech(rows: &mut Vec<(ScriptElement, String)>, character: &str, dialogue: &str) -> std::ops::RangeInclusive<usize> {
    rows.push((ScriptElement::Action, String::new()));
    rows.push((ScriptElement::Character, character.to_owned()));
    let first = rows.len();
    let mut line = String::new();
    let mut columns = 0;
    for word in dialogue.split_whitespace() {
        let length = word.chars().count();
        if !line.is_empty() && columns + 1 + length > DIALOGUE_COLUMNS {
            rows.push((ScriptElement::Dialogue, std::mem::take(&mut line)));
            columns = 0;
        }
        if !line.is_empty() {
            line.push(' ');
            columns += 1;
        }
        line.push_str(word);
        columns += length;
    }
    rows.push((ScriptElement::Dialogue, line));
    first..=rows.len() - 1
}

/// One question and its answer: the rows a take of the exchange covers and the rows its marks sit on.
struct HelpExchange {
    question: ScriptLineId,
    question_end: ScriptLineId,
    reply: ScriptLineId,
    end: ScriptLineId,
}

impl HelpExchange {
    /// Adds `scene`'s takes of this exchange, marked at each speech, under `slate` (a new setup the first time).
    fn stage(
        &self,
        session: &mut Session,
        item: ItemId,
        scene: DemoScene,
        source: ItemId,
        slate: &mut Option<u64>,
        final_exchange: &HelpExchange,
    ) -> Result<(), String> {
        let resets = match scene {
            DemoScene::Dunes => 2,
            DemoScene::Plasma => 3,
            _ => 1,
        };
        let view = filmcraft_engine::clip_ops::source_view(session, source).ok_or(tl!("Example clip unavailable"))?;
        let frames = view.rate.frame_at(view.end - view.start);
        for reset in 0..resets {
            let question_only = scene == DemoScene::Dunes && reset == 0;
            let end = if question_only {
                self.question_end
            } else if scene == DemoScene::Forest {
                final_exchange.end
            } else {
                self.end
            };
            let added = session
                .execute("script.addTake", json!({"item":item.0,"source":source.0,"slate":*slate,"startLine":self.question.0,"endLine":end.0}))
                .map_err(|e| e.to_string())?;
            *slate = added["slate"].as_u64();
            // Treat each reset as a separate reading within the same source clip.
            let first_frame = frames * reset / resets;
            let reply_frame = first_frame + frames / (3 * resets);
            let mut marks = vec![(self.question, first_frame)];
            if !question_only {
                marks.push((self.reply, reply_frame));
            }
            if scene == DemoScene::Forest {
                marks.extend([(final_exchange.question, frames * 2 / 3), (final_exchange.reply, frames * 5 / 6)]);
            }
            for (line, frame) in marks {
                let time = view.start + view.rate.tick_of(frame);
                session.execute("script.addMark", json!({"item":item.0,"take":added["take"],"line":line.0,"sourceTime":time.0})).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
}

/// The practice screenplay: four editable setup rows, the scene heading, the introduction and one exchange per step.
fn help_document() -> Result<(ScriptDocument, Vec<HelpExchange>), String> {
    let mut rows = vec![(ScriptElement::Action, String::new()); ScriptDocument::LEADING_SETUP_ROWS];
    rows.push((ScriptElement::SceneHeading, tl!("INT. CUTTING ROOM - DAY").to_owned()));
    let question = speech(&mut rows, tl!("USER"), tl!("What’s a lined script for?"));
    let answer = speech(
        &mut rows,
        tl!("HELP"),
        tl!(
            "In scripted film and TV, editors use it to see which takes cover each line and compare readings of the same dialogue. These clips are examples. Usually you’d see actors delivering these lines."
        ),
    );
    let mut passages = vec![[*question.start(), *question.end(), *answer.start(), *answer.end()]];
    for (index, (_, _, question, answer)) in guide_steps().into_iter().enumerate() {
        let question = speech(&mut rows, tl!("USER"), question);
        let answer = speech(&mut rows, tl!("HELP"), &tlf!("Step #{number}: {answer}", number = index + 1, answer));
        passages.push([*question.start(), *question.end(), *answer.start(), *answer.end()]);
    }
    rows.push((ScriptElement::Action, String::new()));
    let mut doc = ScriptDocument::new();
    for (element, text) in rows {
        let id = ScriptLineId(doc.alloc_id()?);
        let scene = (element == ScriptElement::SceneHeading).then(|| "1".to_owned());
        doc.lines.push(ScriptLine { id, text, element: Some(element), scene, page: None });
    }
    doc.validate()?;
    let coverage = passages
        .into_iter()
        .map(|indices| {
            let [question, question_end, reply, end] = indices.map(|i| doc.lines[i].id);
            HelpExchange { question, question_end, reply, end }
        })
        .collect();
    Ok((doc, coverage))
}

/// Shows Help: a fresh practice script, whatever the last visit changed.
pub(super) fn open(app: &mut FilmcraftApp) {
    close_example(app);
    match Practice::new(&app.session) {
        Ok(help) => {
            app.ui.script.ensure_tab(None);
            app.ui.script.reset_document(None);
            app.script_practice = Some(help);
            app.ui.script.practicing = true;
            app.ui.script.scroll_to_line = document(app).and_then(|doc| doc.lines.first().map(|line| line.id.0));
        }
        Err(error) => app.ui.status = error,
    }
}

/// The shown document: the open project script, else Help's practice script while Help is shown.
pub(super) fn document(app: &FilmcraftApp) -> Option<Arc<ScriptDocument>> {
    if let Some(id) = app.ui.script.item {
        match &app.session.project.item(ItemId(id))?.kind {
            ItemKind::Script(doc) => Some(Arc::clone(doc)),
            _ => None,
        }
    } else {
        practice(app)?.doc().cloned()
    }
}

fn practice(app: &FilmcraftApp) -> Option<&Practice> {
    app.script_practice.as_ref().filter(|_| app.ui.script.practicing)
}

/// The edit revision of the shown document's session.
pub(super) fn revision(app: &FilmcraftApp) -> u64 {
    practice(app).map_or(app.session.revision, |help| help.session.revision)
}

/// Undo and Redo's enabled state while Help is shown, from its own history; `None` for other commands or when Help
/// is not shown.
pub(crate) fn history_enabled(app: &FilmcraftApp, id: &str) -> Option<bool> {
    let help = practice(app)?;
    match id {
        "edit.undo" => Some(help.session.history.can_undo()),
        "edit.redo" => Some(help.session.history.can_redo()),
        _ => None,
    }
}

/// Runs a Script command: one on Help's script (its `item` is null) and Undo or Redo while Help is shown run in the
/// private session; everything else runs in the project's. A cue on an example clip opens it in the private monitor.
pub(crate) fn execute(app: &mut FilmcraftApp, id: &str, mut params: Value) -> Result<Value, String> {
    let history = matches!(id, "edit.undo" | "edit.redo");
    let practice_edit = id.starts_with("script.") && params.get("item").is_some_and(Value::is_null);
    if !app.ui.script.practicing || !(history || practice_edit) {
        return app.session.execute(id, params).map_err(|e| e.to_string());
    }
    let help = app.script_practice.as_mut().ok_or(tl!("Open Help first"))?;
    if history {
        let result = help.session.execute(id, params).map_err(|e| e.to_string())?;
        // Undo may restore an earlier snapshot, with different source items and IDs.
        help.item = help.session.project.items.values().find(|item| item.as_script().is_some()).ok_or(tl!("Help script unavailable"))?.id;
        help.sources = Weak::new();
        return Ok(result);
    }
    if !Weak::ptr_eq(&help.sources, &Arc::downgrade(&app.session.project)) {
        let doc = help.doc().cloned().ok_or(tl!("Help script unavailable"))?;
        help.item = Practice::install(&mut help.session, &app.session, &help.examples, doc);
        help.sources = Arc::downgrade(&app.session.project);
    }
    help.session.prefs.timeline = app.session.prefs.timeline.clone();
    help.session.prefs.playback.lined_script_preroll_seconds = app.session.prefs.playback.lined_script_preroll_seconds;
    params["item"] = json!(help.item.0);
    let focus = params["focus"].as_bool().unwrap_or(true);
    let result = help.session.execute(id, params).map_err(|e| e.to_string())?;
    if matches!(id, "script.cueLine" | "script.cueMark") {
        if let Some(source) = help.session.state.source_item.filter(|id| help.examples.item(*id).is_some()) {
            let time = help.session.state.source_playhead;
            open_example(app, source, Some(time), focus)?;
            return Ok(result);
        }
        close_example(app);
        app.session.execute("source.open", json!({"item":result["item"], "focus":focus})).map_err(|e| e.to_string())?;
        app.session.execute("source.setPlayhead", json!({"time":result["time"]})).map_err(|e| e.to_string())?;
    }
    Ok(result)
}

/// The private project of the example clip `source`, while Help is shown. An example that isn't in the user's bins
/// uses a private Source monitor: its ordinary playback, marks and transport can never edit or save the user's project.
pub(super) fn examples(app: &FilmcraftApp, source: ItemId) -> Option<Arc<Project>> {
    let project = &practice(app)?.examples;
    project.item(source).map(|_| project.clone())
}

/// The session `source` belongs to: Help's for an example clip, else the project's.
pub(super) fn source_session(app: &FilmcraftApp, source: ItemId) -> &Session {
    practice(app).filter(|help| help.examples.item(source).is_some()).map_or(&app.session, |help| &help.session)
}

/// The app whose Source monitor is shown: the private example monitor while it shows, else `app`.
pub(crate) fn visible_source(app: &FilmcraftApp) -> &FilmcraftApp {
    visible_example(app).unwrap_or(app)
}

/// Whether Source shows an example clip of Help.
pub(crate) fn example_visible(app: &FilmcraftApp) -> bool {
    visible_example(app).is_some()
}

fn visible_example(app: &FilmcraftApp) -> Option<&FilmcraftApp> {
    app.script_practice
        .as_ref()
        .and_then(|help| help.preview.as_deref())
        .filter(|preview| Arc::ptr_eq(&preview.session.project_instance, &app.session.project_instance))
}

/// The private example monitor, when one is open.
pub(crate) fn example_monitor(app: &mut FilmcraftApp) -> Option<&mut FilmcraftApp> {
    app.script_practice.as_mut()?.preview.as_deref_mut()
}

/// Runs `show` on the private example monitor with the app's audio output and automation registry, so what it draws
/// and plays is the app's, on the app's stepped time in a headless harness; `None` when no example shows. A monitor of a project that was closed since is closed.
pub(crate) fn with_example_monitor<R>(app: &mut FilmcraftApp, show: impl FnOnce(&mut FilmcraftApp) -> R) -> Option<R> {
    if app.script_practice.as_ref()?.preview.as_ref().is_some_and(|monitor| !Arc::ptr_eq(&monitor.session.project_instance, &app.session.project_instance)) {
        close_example(app);
    }
    let monitor = app.script_practice.as_mut()?.preview.as_deref_mut()?;
    monitor.ui.language.clone_from(&app.ui.language);
    monitor.stepped_time = app.stepped_time;
    if app.stepped_time {
        monitor.ui_clock = app.ui_clock;
    }
    std::mem::swap(&mut monitor.audio, &mut app.audio);
    std::mem::swap(&mut monitor.auto, &mut app.auto);
    let result = show(monitor);
    std::mem::swap(&mut monitor.auto, &mut app.auto);
    std::mem::swap(&mut monitor.audio, &mut app.audio);
    Some(result)
}

/// Closes the private example monitor, stopping its playback; Source shows the project's clip again.
pub(crate) fn close_example(app: &mut FilmcraftApp) {
    if let Some(mut monitor) = app.script_practice.as_mut().and_then(|help| help.preview.take()) {
        std::mem::swap(&mut monitor.audio, &mut app.audio);
        monitor.stop_source();
        std::mem::swap(&mut monitor.audio, &mut app.audio);
    }
}

/// Shows a take's `source` in Source without taking the keys: an example clip in the private monitor, a project clip
/// in the project's Source (opened only when another clip shows).
pub(super) fn open_take_source(app: &mut FilmcraftApp, source: ItemId) -> Result<(), String> {
    if examples(app, source).is_some() {
        return open_example(app, source, None, false);
    }
    close_example(app);
    if app.session.state.source_item != Some(source) {
        app.session.execute("source.open", json!({"item":source.0,"focus":false})).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Opens the example clip `source` in the private Source monitor, at `time` when given, and shows Source; `focus`
/// false leaves the keys with the panel that had them.
pub(super) fn open_example(app: &mut FilmcraftApp, source: ItemId, time: Option<Tick>, focus: bool) -> Result<(), String> {
    app.stop_source();
    let help = app.script_practice.as_mut().ok_or(tl!("Open Help first"))?;
    let monitor = help.preview.get_or_insert_with(|| {
        let mut session = Session::new(app.session.services.clone());
        session.project = help.examples.clone();
        session.project_instance = app.session.project_instance.clone();
        session.media = app.session.media.clone();
        session.prefs = app.session.prefs.clone();
        // The monitor draws in the app's window; its own repaint wake goes to a context of its own.
        let mut monitor = Box::new(FilmcraftApp::with_frames(session, app.frames.clone(), &egui::Context::default()));
        monitor.ui.focused = PanelKind::Source;
        monitor
    });
    if time.is_some() || monitor.session.state.source_item != Some(source) {
        std::mem::swap(&mut monitor.audio, &mut app.audio);
        monitor.stop_source();
        std::mem::swap(&mut monitor.audio, &mut app.audio);
        monitor.session.execute("source.open", json!({"item": source.0})).map_err(|e| e.to_string())?;
        if let Some(time) = time {
            monitor.session.execute("source.setPlayhead", json!({"time":time.0})).map_err(|e| e.to_string())?;
        }
        drop(monitor.session.drain_events());
    }
    let previous = app.ui.focused;
    app.show_panel(PanelKind::Source);
    if !focus {
        app.ui.focused = previous;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> FilmcraftApp {
        FilmcraftApp::new(Session::default(), &egui::Context::default())
    }

    /// An example plays on the stepped time of the headless harness its window runs in.
    #[test]
    fn an_example_plays_on_the_harness_stepped_time() {
        let mut app = app();
        app.audio = None;
        open(&mut app);
        let source = document(&app).unwrap().slates[0].takes[0].source.unwrap();
        open_example(&mut app, source, Some(Tick::ZERO), true).unwrap();
        example_monitor(&mut app).unwrap().play_source().unwrap();
        let mut harness = egui_kittest::Harness::builder().with_size(egui::vec2(1280.0, 800.0)).with_step_dt(0.25).build_eframe(move |cc| {
            crate::framework::install_headless(&cc.egui_ctx);
            app
        });
        harness.step();
        example_monitor(harness.state_mut()).unwrap().ui_clock_offset = Some(1_000.0);
        let position = |app: &FilmcraftApp| visible_source(app).session.state.source_playhead.seconds();
        let (time, from) = (harness.ctx.input(|i| i.time), position(harness.state()));
        for _ in 0..4 {
            harness.step();
        }
        let (simulated, played) = (harness.ctx.input(|i| i.time) - time, position(harness.state()) - from);
        assert!(simulated >= 1.0);
        assert!((played - simulated).abs() < 0.1, "{simulated} s of steps played {played:.3} s");
    }

    #[test]
    fn each_help_exchange_has_example_coverage_and_marks_on_both_speakers() {
        let help = Practice::new(&Session::default()).unwrap();
        let doc = help.doc().unwrap();
        let mut covered = std::collections::HashSet::new();
        let mut sources = std::collections::HashSet::new();
        assert_eq!(doc.slates.len(), guide_steps().len() + 1);
        let last_dialogue = doc.lines.iter().rev().find(|line| line.element == Some(ScriptElement::Dialogue)).unwrap().id;
        for setup in &doc.slates {
            for take in &setup.takes {
                sources.insert(take.source.unwrap());
                let (start, end) = doc.line_range(take.start_line, take.end_line).unwrap();
                let passage = &doc.lines[start..=end];
                covered.extend(passage.iter().map(|line| line.id));
                let speech_starts = std::iter::once(take.start_line)
                    .chain(passage.windows(2).filter(|pair| pair[0].element == Some(ScriptElement::Character)).map(|pair| pair[1].id));
                assert!(take.marks.iter().map(|mark| mark.line).eq(speech_starts));
                assert!(take.marks.windows(2).all(|pair| pair[0].source_time < pair[1].source_time));
            }
        }
        assert_eq!(sources.len(), DemoScene::ALL.len());
        let setup = |scene: DemoScene| doc.slates.iter().find(|setup| setup.name == scene.file_name()).unwrap();
        let dunes = &setup(DemoScene::Dunes).takes;
        assert_eq!(dunes.len(), 2);
        assert_eq!(dunes[0].source, dunes[1].source);
        assert_eq!(dunes[0].start_line, dunes[1].start_line);
        let (_, first_end) = doc.line_range(dunes[0].start_line, dunes[0].end_line).unwrap();
        assert_eq!(doc.lines[first_end].element, Some(ScriptElement::Dialogue));
        assert!(doc.lines[first_end + 1].text.is_empty());
        assert_eq!(dunes[0].marks.len(), 1);
        assert_eq!(dunes[1].marks.len(), 2);
        assert_eq!(setup(DemoScene::Forest).takes[0].end_line, last_dialogue);
        let neon = &setup(DemoScene::Plasma).takes;
        assert_eq!(neon.len(), 3);
        assert!(neon.windows(2).all(|pair| pair[0].source == pair[1].source && pair[0].marks[1].source_time < pair[1].marks[0].source_time));
        assert!(doc.lines.iter().filter(|line| line.element == Some(ScriptElement::Dialogue)).all(|line| covered.contains(&line.id)));
    }

    #[test]
    fn help_ends_with_one_editable_blank_row() {
        let mut app = app();
        open(&mut app);
        let doc = document(&app).expect("Help script");
        let last = doc.lines.last().unwrap();
        assert!(last.text.is_empty());
        assert!(doc.lines[doc.lines.len() - 2].text.ends_with('.'));
        assert!(doc.lines.iter().filter(|line| line.text == "USER" || line.text == "HELP").all(|line| line.element == Some(ScriptElement::Character)));
    }

    #[test]
    fn help_mark_respects_changes_to_the_playback_preference() {
        let mut app = app();
        open(&mut app);
        let original = document(&app).unwrap();
        let take = &original.slates[0].takes[0];
        let mark = &take.marks[1];
        let params = json!({"item":null,"take":take.id,"mark":mark.id});
        let lead_in = execute(&mut app, "script.cueMark", params.clone()).unwrap();
        app.session.execute("prefs.set", json!({"key":"playback.linedScriptPrerollSeconds","value":0.0})).unwrap();
        let exact = execute(&mut app, "script.cueMark", params).unwrap();
        assert_eq!(exact["time"], mark.source_time.0);
        assert!(lead_in["time"].as_i64().unwrap() < mark.source_time.0);
        assert_eq!(example_monitor(&mut app).unwrap().session.state.source_playhead, mark.source_time);
        assert_eq!(document(&app).unwrap(), original);
    }

    #[test]
    fn example_transport_respects_explicit_targets_and_protects_the_sequence() {
        let mut session = Session::default();
        session.execute("file.newSequence", json!({"name":"Program","fps":24})).unwrap();
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(session, &ctx);
        open(&mut app);
        let source = document(&app).unwrap().slates[0].takes[0].source.unwrap();
        open_example(&mut app, source, None, false).unwrap();
        app.ui.focused = PanelKind::Timeline;
        let live_time = app.session.state.source_playhead;
        crate::menus::invoke_command(&mut app, &ctx, "source.setPlayhead", json!({"seconds":1})).unwrap();
        assert!(example_monitor(&mut app).unwrap().session.state.source_playhead > Tick::ZERO);
        assert_eq!(app.session.state.source_playhead, live_time);
        app.ui.focused = PanelKind::Source;
        let before = app.session.active_sequence().unwrap().markers.len();
        crate::menus::invoke_command(&mut app, &ctx, "markers.add", json!({"target":"program","seconds":1})).unwrap();
        assert_eq!(app.session.active_sequence().unwrap().markers.len(), before + 1);
        let project = app.session.project.clone();
        for command in ["source.insert", "source.overwrite"] {
            assert_eq!(
                crate::menus::invoke_command(&mut app, &ctx, command, json!({})).unwrap_err(),
                tl!("Open a project clip in Source to insert or overwrite.")
            );
            assert!(Arc::ptr_eq(&project, &app.session.project));
        }
    }

    #[test]
    fn recording_help_uses_its_private_source_and_disarms_after_transport_restarts() {
        let mut session = Session::default();
        session.execute("file.newSequence", json!({})).unwrap();
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(session, &ctx);
        open(&mut app);
        let project = app.session.project.clone();
        let doc = document(&app).unwrap();
        let take = &doc.slates[0].takes[0];
        let mark = &take.marks[0];
        app.ui.script.selected_take = Some(take.id.0);
        app.ui.script.selected_lines = Some((mark.line.0, mark.line.0));
        open_example(&mut app, take.source.unwrap(), Some(Tick::from_seconds_f64(1.0)), false).unwrap();
        let time = visible_source(&app).session.state.source_playhead;
        app.play(1.0);
        assert!(app.playback.playing);
        super::super::toggle_screening(&mut app, &ctx, true).unwrap();
        assert!(!app.playback.playing, "starting a Help pass stops Program");
        assert_eq!(visible_source(&app).session.state.source_playhead, time);
        super::super::add_mark_at_selection(&mut app).unwrap();
        assert_eq!(document(&app).unwrap().take(take.id).unwrap().marks[0].source_time, time);
        assert!(visible_source(&app).source_playback.clock.playing);
        let preview = example_monitor(&mut app).unwrap();
        preview.stop_source();
        preview.play_source().unwrap();
        assert!(super::super::active_screening(&app).is_none());
        assert!(app.session.state.source_item.is_none());
        assert!(Arc::ptr_eq(&app.session.project, &project));
    }

    #[test]
    fn sample_takes_cue_and_mark_in_an_empty_project_without_becoming_project_media() {
        let mut app = app();
        let live = app.session.project.clone();
        open(&mut app);
        let doc = document(&app).unwrap();
        let slate = doc.slates.first().expect("opening setup");
        let [first, second] = slate.takes.as_slice() else { panic!("expected two example takes") };
        assert_ne!(first.source, second.source);
        assert_eq!(first.start_line, second.start_line);
        assert_eq!(first.end_line, second.end_line);
        assert_eq!(doc.lines[doc.line_index(first.start_line).unwrap()].element, Some(ScriptElement::Dialogue));
        assert!(!history_enabled(&app, "edit.undo").unwrap());

        for take in &slate.takes {
            execute(&mut app, "script.cueLine", json!({"item":null,"take":take.id.0,"line":take.start_line.0})).unwrap();
            let monitor = example_monitor(&mut app).unwrap();
            assert_eq!(monitor.session.state.source_item, take.source);
            assert!(monitor.session.source(take.source.unwrap()).is_some());
            monitor.session.execute("source.setPlayhead", json!({"seconds":2})).unwrap();
            let time = monitor.session.state.source_playhead;
            let [question, answer] = take.marks.as_slice() else { panic!("expected both dialogue cues") };
            assert_eq!(question.line, take.start_line);
            assert!(doc.lines[doc.line_index(answer.line).unwrap()].text.starts_with("In scripted film"));
            assert!(answer.source_time > question.source_time);
            app.ui.script.selected_mark = Some(question.id.0);
            app.ui.script.selected_take = Some(take.id.0);
            app.ui.script.selected_lines = Some((take.start_line.0, take.start_line.0));
            crate::panels::script::add_mark_at_selection(&mut app).unwrap();
            assert_eq!(document(&app).unwrap().take(take.id).unwrap().marks[0].source_time, time);
        }
        open(&mut app);
        assert_eq!(document(&app).unwrap().slates, doc.slates);
        assert!(Arc::ptr_eq(&live, &app.session.project));
        assert!(app.session.state.source_item.is_none());
    }
}
