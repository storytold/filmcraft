//! Editable Help screenplay, kept in a private editing session for the current visit.

use super::{Arc, FilmcraftApp, ItemId, ItemKind, ScriptDocument, Value, guide_steps, json};
use filmcraft_engine::Session;
use filmcraft_media::{DemoScene, Generator, generators::GeneratorSource};
use filmcraft_project::MediaRef;
use filmcraft_project::{BinEntry, Label, Project, ScriptElement, ScriptLine, ScriptLineId};
use filmcraft_time::Tick;
use std::sync::Weak;

const DIALOGUE_COLUMNS: usize = 35;

/// The private session has the regular engine undo stack and no autosave or file path.
pub(crate) struct Practice {
    session: Session,
    item: ItemId,
    sources: Weak<Project>,
    examples: Arc<Project>,
    example_slates: Vec<u64>,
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
        // Opening Help only needs its example sources. Copy the other project items on the first practice operation.
        let project = Arc::make_mut(&mut session.project);
        project.next_id = live.project.next_id;
        project.items.extend(examples.items.clone());
        let item = project.add_item(tl!("Help"), Label::Blue, ItemKind::Script(Arc::new(doc)), None);
        let mut example_slates = Vec::new();
        let mut sources = example_sources.into_iter();
        let final_exchange = passages.last().ok_or(tl!("Help script unavailable"))?;
        for (index, exchange) in passages.iter().enumerate() {
            let mut slate = None;
            // Compare two readings of the introduction, then give each numbered step its own setup.
            for (scene, source) in sources.by_ref().take(if index == 0 { 2 } else { 1 }) {
                exchange.stage(&mut session, item, scene, source, &mut slate, final_exchange)?;
            }
            if let Some(id) = slate {
                example_slates.push(id);
            }
        }
        session.history.clear();
        Ok(Self { session, item, sources: Weak::new(), examples: Arc::new(examples), example_slates, preview: None })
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

/// Author each speech as individually markable screenplay lines. Resizing and
/// changing the viewer font can soft-wrap these lines without moving their marks.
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

struct HelpExchange {
    question: ScriptLineId,
    question_end: ScriptLineId,
    reply: ScriptLineId,
    end: ScriptLineId,
}

impl HelpExchange {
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

pub(super) fn open(app: &mut FilmcraftApp) {
    close_example(app);
    match Practice::new(&app.session) {
        Ok(help) => {
            app.ui.script.ensure_tab(None);
            app.ui.script.reset_document(None);
            app.script_practice = Some(help);
            app.ui.script.practicing = true;
            app.ui.script.scroll_to_line = document(app).and_then(|doc| doc.lines.first()).map(|line| line.id.0);
        }
        Err(error) => app.ui.status = error,
    }
}

pub(super) fn document(app: &FilmcraftApp) -> Option<&Arc<ScriptDocument>> {
    if let Some(id) = app.ui.script.item {
        match &app.session.project.item(ItemId(id))?.kind {
            ItemKind::Script(doc) => Some(doc),
            _ => None,
        }
    } else {
        practice(app)?.doc()
    }
}

fn practice(app: &FilmcraftApp) -> Option<&Practice> {
    app.script_practice.as_ref().filter(|_| app.ui.script.practicing)
}

/// Stagger the staged thumbnails so the next one leaves the preceding candle visible.
pub(super) fn example_lane(app: &FilmcraftApp, slate: u64) -> Option<usize> {
    practice(app)?.example_slates.iter().position(|&id| id == slate).map(|index| index % 2)
}

pub(super) fn revision(app: &FilmcraftApp) -> u64 {
    practice(app).map_or(app.session.revision, |help| help.session.revision)
}

pub(crate) fn history_enabled(app: &FilmcraftApp, id: &str) -> Option<bool> {
    let help = practice(app)?;
    match id {
        "edit.undo" => Some(help.session.history.can_undo()),
        "edit.redo" => Some(help.session.history.can_redo()),
        _ => None,
    }
}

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

/// An example that isn't in the user's bins uses a private Source monitor. Its
/// ordinary playback, marks and transport can never edit or save the user's project.
pub(super) fn examples(app: &FilmcraftApp, source: ItemId) -> Option<Arc<Project>> {
    let project = &practice(app)?.examples;
    project.item(source).map(|_| project.clone())
}

pub(super) fn source_session(app: &FilmcraftApp, source: ItemId) -> &Session {
    practice(app).filter(|help| help.examples.item(source).is_some()).map_or(&app.session, |help| &help.session)
}

pub(super) fn visible_source(app: &FilmcraftApp) -> &FilmcraftApp {
    visible_example(app).unwrap_or(app)
}

pub(crate) fn example_visible(app: &FilmcraftApp) -> bool {
    visible_example(app).is_some()
}

fn visible_example(app: &FilmcraftApp) -> Option<&FilmcraftApp> {
    app.script_practice
        .as_ref()
        .and_then(|help| help.preview.as_deref())
        .filter(|preview| Arc::ptr_eq(&preview.session.project_instance, &app.session.project_instance))
}

pub(crate) fn example_monitor(app: &mut FilmcraftApp) -> Option<&mut FilmcraftApp> {
    app.script_practice.as_mut()?.preview.as_deref_mut()
}

pub(crate) fn with_example_monitor<R>(app: &mut FilmcraftApp, show: impl FnOnce(&mut FilmcraftApp) -> R) -> Option<R> {
    if app.script_practice.as_ref()?.preview.as_ref().is_some_and(|monitor| !Arc::ptr_eq(&monitor.session.project_instance, &app.session.project_instance)) {
        close_example(app);
    }
    let monitor = app.script_practice.as_mut()?.preview.as_deref_mut()?;
    monitor.tokens = app.tokens;
    monitor.ui.language = app.ui.language;
    std::mem::swap(&mut monitor.audio, &mut app.audio);
    std::mem::swap(&mut monitor.auto, &mut app.auto);
    let result = show(monitor);
    std::mem::swap(&mut monitor.auto, &mut app.auto);
    std::mem::swap(&mut monitor.audio, &mut app.audio);
    Some(result)
}

pub(crate) fn close_example(app: &mut FilmcraftApp) {
    if let Some(mut monitor) = app.script_practice.as_mut().and_then(|help| help.preview.take()) {
        std::mem::swap(&mut monitor.audio, &mut app.audio);
        monitor.stop_source();
        std::mem::swap(&mut monitor.audio, &mut app.audio);
    }
}

pub(super) fn open_example(app: &mut FilmcraftApp, source: ItemId, time: Option<Tick>, focus: bool) -> Result<(), String> {
    app.stop_source();
    let help = app.script_practice.as_mut().ok_or(tl!("Open Help first"))?;
    let monitor = help.preview.get_or_insert_with(|| {
        let mut session = Session::new(app.session.services.clone());
        session.project = help.examples.clone();
        session.project_instance = app.session.project_instance.clone();
        session.media = app.session.media.clone();
        session.prefs = app.session.prefs.clone();
        let mut monitor = Box::new(FilmcraftApp::with_frames(session, app.frames.clone()));
        monitor.ui.focused = crate::dock::PanelKind::Source;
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
    app.show_panel(crate::dock::PanelKind::Source);
    if !focus {
        app.ui.focused = previous;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn help_mark_respects_changes_to_the_playback_preference() {
        let mut app = FilmcraftApp::new(Session::default());
        open(&mut app);
        let original = document(&app).unwrap().clone();
        let take = &original.slates[0].takes[0];
        let mark = &take.marks[1];
        let params = json!({"item":null,"take":take.id,"mark":mark.id});
        let lead_in = execute(&mut app, "script.cueMark", params.clone()).unwrap();
        app.session.execute("prefs.set", json!({"key":"playback.linedScriptPrerollSeconds","value":0.0})).unwrap();
        let exact = execute(&mut app, "script.cueMark", params).unwrap();
        assert_eq!(exact["time"], mark.source_time.0);
        assert!(lead_in["time"].as_i64().unwrap() < mark.source_time.0);
        assert_eq!(example_monitor(&mut app).unwrap().session.state.source_playhead, mark.source_time);
        assert_eq!(document(&app).unwrap(), &original);
    }

    #[test]
    fn example_transport_respects_explicit_targets_and_protects_the_sequence() {
        use crate::{dock::PanelKind, menus::invoke_command};
        let mut session = Session::default();
        session.execute("file.newSequence", json!({"name":"Program","fps":24})).unwrap();
        let mut app = FilmcraftApp::new(session);
        let ctx = egui::Context::default();
        open(&mut app);
        let source = document(&app).unwrap().slates[0].takes[0].source.unwrap();
        open_example(&mut app, source, None, false).unwrap();
        app.ui.focused = PanelKind::Timeline;
        let live_time = app.session.state.source_playhead;
        invoke_command(&mut app, &ctx, "source.setPlayhead", json!({"seconds":1})).unwrap();
        assert!(example_monitor(&mut app).unwrap().session.state.source_playhead > Tick::ZERO);
        assert_eq!(app.session.state.source_playhead, live_time);
        app.ui.focused = PanelKind::Source;
        let before = app.session.active_sequence().unwrap().markers.len();
        invoke_command(&mut app, &ctx, "markers.add", json!({"target":"program","seconds":1})).unwrap();
        assert_eq!(app.session.active_sequence().unwrap().markers.len(), before + 1);
        let project = app.session.project.clone();
        for command in ["source.insert", "source.overwrite"] {
            assert_eq!(invoke_command(&mut app, &ctx, command, json!({})).unwrap_err(), tl!("Open a project clip in Source to insert or overwrite."));
            assert!(Arc::ptr_eq(&project, &app.session.project));
        }
    }

    #[test]
    fn recording_help_uses_its_private_source_and_disarms_after_transport_restarts() {
        let mut app = FilmcraftApp::new(Session::default());
        app.session.execute("file.newSequence", json!({})).unwrap();
        open(&mut app);
        let project = app.session.project.clone();
        let doc = document(&app).unwrap().clone();
        let take = &doc.slates[0].takes[0];
        let mark = &take.marks[0];
        app.ui.script.selected_take = Some(take.id.0);
        app.ui.script.selected_lines = Some((mark.line.0, mark.line.0));
        let ctx = egui::Context::default();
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
        let mut app = FilmcraftApp::new(Session::default());
        let live = app.session.project.clone();
        open(&mut app);
        let doc = document(&app).unwrap().clone();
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
