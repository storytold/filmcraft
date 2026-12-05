//! The Learn panel, Help ▸ Learn FilmCraft…, the first-launch notice and the safe start/exit flow
//! of a tour (spec §7.8).
//!
//! Starting a lesson: unsaved changes ask Save / Don't Save / Cancel first (Cancel changes
//! nothing); the project path, workspace and layout in use are remembered; the lesson's demo
//! checkpoint opens (`learn.openCheckpoint`); the Learning workspace is shown with the Learn panel
//! added in memory. Leaving (exit, the last step, or the app closing) puts the remembered project,
//! workspace and layout back. Nothing in this path writes `workspaces.json`.
//!
//! UI commands: `help.learn`, `learn.start {lesson}`, `learn.continue`, `learn.restart
//! {lesson?}`, `learn.resetDemo`, `learn.exit`, `learn.dismissNotice`. Automation ids:
//! `learn.session.basic`, `learn.session.everything`, `learn.lesson.<id>`, `learn.continue`,
//! `learn.restart`, `learn.reset_demo`, `learn.exit`, `learn.notice`, `learn.notice.start`,
//! `learn.notice.dismiss`.

use egui::{Rect, RichText};
use serde_json::{Value, json};

use super::lesson::{Lesson, Session};
use super::{Progress, Tour};
use crate::FilmcraftApp;
use crate::dock::{self, PanelKind};
use crate::state::ClipDialogDraft;

/// What to put back when a tour ends.
#[derive(Clone, Debug)]
pub struct Home {
    /// The project file open before the tour (`None`: an untitled project or none).
    pub project: Option<String>,
    /// The `document_epoch` of the tour's demo project once it is open: while the open project
    /// still has it, the demo is the one open; after File > Open (or New) mid-tour it is the
    /// user's own project, which leaving the tour never closes.
    pub demo: Option<u64>,
    /// An untitled project open before the tour, unchanged (unsaved changes were offered for
    /// saving first): put back on leaving the tour instead of an empty project.
    pub untitled: Option<(std::sync::Arc<filmcraft_project::Project>, filmcraft_engine::EditorState)>,
    pub workspace: String,
    pub dock: dock::Layout,
}

#[derive(Debug)]
pub struct LearnState {
    pub progress: Progress,
    /// Set while a tour runs: where to return.
    pub home: Option<Home>,
    /// The course the panel lists.
    pub session: Session,
    /// The host offers the first-launch notice (the desktop and web apps set it; a test or
    /// automation harness leaves it off, so the notice never covers what it drives).
    pub offer_notice: bool,
    /// The first-launch notice was closed (Start) this session.
    pub notice_closed: bool,
    /// The notice took focus once.
    notice_focused: bool,
    /// Move keyboard focus into the panel on its next draw (Help ▸ Learn FilmCraft…).
    pub focus_panel: bool,
    /// The data directory progress is kept in (`None`: in memory only, except on the web).
    dir: Option<std::path::PathBuf>,
    lessons: Option<Vec<Lesson>>,
}

impl LearnState {
    pub fn new(dir: &Option<std::path::PathBuf>) -> LearnState {
        #[cfg(target_arch = "wasm32")]
        let progress = Progress::load();
        #[cfg(not(target_arch = "wasm32"))]
        let progress = dir.as_deref().map(Progress::load_in).unwrap_or_default();
        LearnState {
            progress,
            home: None,
            session: Session::Basic,
            offer_notice: false,
            notice_closed: false,
            notice_focused: false,
            focus_panel: false,
            dir: dir.clone(),
            lessons: None,
        }
    }

    pub fn save_progress(&self) {
        #[cfg(target_arch = "wasm32")]
        self.progress.save();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(d) = &self.dir {
            self.progress.save_in(d);
        }
    }

    fn lessons(&mut self) -> &[Lesson] {
        self.lessons.get_or_insert_with(|| {
            super::load_all().unwrap_or_else(|e| {
                log::warn!("lessons: {e}");
                Vec::new()
            })
        })
    }

    fn lesson(&mut self, id: &str) -> Option<Lesson> {
        self.lessons().iter().find(|l| l.id == id).cloned()
    }
}

fn default_checkpoint(session: Session) -> &'static str {
    match session {
        Session::Basic => "basic/start",
        Session::Everything => "everything/full",
    }
}

/// The Learn UI commands. `None` for other ids.
pub fn route(app: &mut FilmcraftApp, id: &str, params: &Value) -> Option<Result<Value, String>> {
    let r = match id {
        "help.learn" => {
            app.show_panel(PanelKind::Learn);
            app.learn_state.focus_panel = true;
            Ok(json!({"panel": "Learn"}))
        }
        "learn.start" => match params["lesson"].as_str() {
            Some(lesson) => request_start(app, lesson),
            None => Err(tl!("Name the lesson to start.").into()),
        },
        "learn.continue" => match app.learn_state.progress.current.clone() {
            // a checkpoint holds the demo project as a lesson begins, not after its steps: resuming
            // part way would show steps whose earlier edits are missing, so the lesson restarts
            Some((lesson, _)) => request_start(app, &lesson).inspect(|_| {
                app.ui.status = tl!("Lessons continue from their first step, so the demo project matches each step.").into();
            }),
            None => Err(tl!("There is no lesson to continue.").into()),
        },
        "learn.restart" => {
            let lesson = params["lesson"]
                .as_str()
                .map(str::to_string)
                .or_else(|| app.learn.as_ref().map(|t| t.lesson().id.clone()))
                .or_else(|| app.learn_state.progress.current.as_ref().map(|c| c.0.clone()));
            match lesson {
                Some(l) => request_start(app, &l),
                None => Err(tl!("There is no lesson to restart.").into()),
            }
        }
        "learn.resetDemo" => reset_demo(app),
        "learn.exit" => {
            if app.learn.is_none() && app.learn_state.home.is_none() {
                Err(tl!("No lesson is running.").into())
            } else {
                if let Some(t) = app.learn.take() {
                    tour_over(app, t, false);
                }
                finish(app);
                Ok(json!({"exited": true}))
            }
        }
        "learn.dismissNotice" => {
            app.learn_state.progress.first_run_dismissed = true;
            app.learn_state.notice_closed = true;
            app.learn_state.save_progress();
            Ok(json!({"dismissed": true}))
        }
        _ => return None,
    };
    if let Err(e) = &r {
        app.ui.status = e.clone();
    }
    Some(r)
}

/// Start `lesson` at its first step: with unsaved changes (outside a tour) the save prompt is
/// asked first.
fn request_start(app: &mut FilmcraftApp, lesson: &str) -> Result<Value, String> {
    if app.learn_state.lesson(lesson).is_none() {
        return Err(tlf!("Unknown lesson: {lesson}", lesson));
    }
    // the demo project of a running tour is disposable: no prompt for it (but a project the
    // user opened mid-tour is theirs)
    if app.session.is_dirty() && !on_demo(app) {
        app.ui.clip_dialog = Some(ClipDialogDraft {
            command: "learn.start".into(),
            params: json!({"lesson": lesson}),
            info: json!({"project": app.session.document_epoch}),
            error: String::new(),
        });
        return Ok(json!({"dialog": "startLesson"}));
    }
    start_now(app, lesson)
}

/// The save prompt was answered Save (and it saved) or Don't Save: start the lesson.
pub(crate) fn start_after_prompt(app: &mut FilmcraftApp, prompt: &ClipDialogDraft) {
    let Some(lesson) = prompt.params["lesson"].as_str() else { return };
    if let Err(e) = start_now(app, lesson) {
        app.ui.status = e;
    }
}

fn start_now(app: &mut FilmcraftApp, id: &str) -> Result<Value, String> {
    let lesson = app.learn_state.lesson(id).ok_or_else(|| tlf!("Unknown lesson: {id}", id))?;
    if let Some(t) = app.learn.take() {
        tour_over(app, t, false);
    }
    let in_tour = app.learn_state.home.is_some();
    let home = app.learn_state.home.take().unwrap_or_else(|| Home {
        project: app.session.path.clone(),
        demo: None,
        untitled: (app.session.path.is_none() && !app.session.is_dirty() && !app.session.project.items.is_empty())
            .then(|| (app.session.project.clone(), app.session.state.clone())),
        workspace: app.ui.workspace.clone(),
        dock: app.ui.dock.clone(),
    });
    let checkpoint = lesson.checkpoint.clone().unwrap_or_else(|| default_checkpoint(lesson.session).to_string());
    app.learn_state.home = Some(home);
    // unsaved changes were offered for saving first (request_start), or are the demo's own
    let opened = match app.session.execute("learn.openCheckpoint", json!({"checkpoint": checkpoint, "force": true})) {
        Ok(r) => r,
        Err(e) => {
            // the project was not replaced: outside a tour nothing changed
            if !in_tour {
                app.learn_state.home = None;
            }
            return Err(e.to_string());
        }
    };
    demo_opened(app, &opened);
    // Learning with the Learn panel, in memory only (never saved)
    app.show_workspace(lesson.workspace.as_deref().unwrap_or("Learning"));
    app.ui.dock = dock::with_learn(&app.ui.dock);
    let tour = Tour::start(&lesson);
    app.learn_state.progress.current = Some((lesson.id.clone(), tour.step()));
    app.learn_state.notice_closed = true;
    app.learn_state.save_progress();
    let step = tour.step();
    app.learn = Some(tour);
    Ok(json!({"lesson": lesson.id, "step": step, "checkpoint": checkpoint}))
}

/// Open the running lesson's checkpoint again (its demo project as the lesson began) and go back
/// to the lesson's first step, which that project matches.
fn reset_demo(app: &mut FilmcraftApp) -> Result<Value, String> {
    let Some(lesson) = app.learn.as_ref().map(|t| t.lesson().clone()) else {
        return Err(tl!("No lesson is running.").into());
    };
    let checkpoint = lesson.checkpoint.clone().unwrap_or_else(|| default_checkpoint(lesson.session).to_string());
    // only the demo's own changes are dropped without asking: a project the user opened is refused
    // while it has unsaved changes
    let force = on_demo(app);
    let r = app.session.execute("learn.openCheckpoint", json!({"checkpoint": checkpoint, "force": force})).map_err(|e| e.to_string())?;
    demo_opened(app, &r);
    if let Some(t) = app.learn.take() {
        tour_over(app, t, false);
    }
    let tour = Tour::start(&lesson);
    note_step(app, &tour);
    app.learn = Some(tour);
    Ok(r)
}

/// Whether the open project is still the running tour's demo (not one the user opened mid-tour).
fn on_demo(app: &FilmcraftApp) -> bool {
    app.learn_state.home.as_ref().is_some_and(|h| h.demo == Some(app.session.document_epoch))
}

/// `learn.openCheckpoint` answered `opened`: remember the demo, and say so when its narration is
/// quiet because the built-in voice cannot speak here (never a silent stand-in passed off as speech).
fn demo_opened(app: &mut FilmcraftApp, opened: &Value) {
    if let Some(home) = app.learn_state.home.as_mut() {
        home.demo = Some(app.session.document_epoch);
    }
    if opened["speech"] == json!(false) {
        app.ui.status = tl!("The built-in voice cannot speak on this system, so the demo narration is silent.").into();
    }
}

/// Note the step a running tour shows, so a later Continue resumes there.
pub(crate) fn note_step(app: &mut FilmcraftApp, tour: &Tour) {
    let now = Some((tour.lesson().id.clone(), tour.step()));
    if app.learn_state.progress.current != now {
        app.learn_state.progress.current = now;
        app.learn_state.save_progress();
    }
}

/// A tour ended (`completed`: its last step finished): record progress and undo its reveals.
pub(crate) fn tour_over(app: &mut FilmcraftApp, mut tour: Tour, completed: bool) {
    if completed {
        app.learn_state.progress.done.insert(tour.lesson().id.clone());
        app.learn_state.progress.current = None;
        app.learn_state.save_progress();
    } else {
        note_step(app, &tour);
    }
    tour.end(app);
}

/// Leave the tour: close the demo, reopen the remembered project (only while the demo is still the
/// open project), and put back the workspace and
/// layout in use before the tour, without saving anything.
pub(crate) fn finish(app: &mut FilmcraftApp) {
    if let Some(t) = app.learn.take() {
        tour_over(app, t, false);
    }
    let demo_open = on_demo(app);
    let Some(home) = app.learn_state.home.take() else { return };
    // a project the user opened mid-tour stays open, untouched
    if demo_open {
        let r = match &home.project {
            Some(path) => app.session.execute("file.open", json!({"path": path})),
            None => match home.untitled.clone() {
                Some((project, state)) => {
                    app.session.restore_untitled(project, state);
                    Ok(json!({}))
                }
                None => app.session.execute("file.closeProject", json!({"force": true})),
            },
        };
        if let Err(e) = r {
            app.ui.status = e.to_string();
        }
    }
    restore_layout(app, home);
}

/// The app is closing mid-tour: put back the workspace and layout (so closing saves the user's
/// own layout, not the tour's) and drop the demo project, so it is not kept for recovery.
pub(crate) fn close_for_exit(app: &mut FilmcraftApp) {
    if let Some(t) = app.learn.take() {
        tour_over(app, t, false);
    }
    let demo_open = on_demo(app);
    let Some(home) = app.learn_state.home.take() else { return };
    // only the demo is dropped: a project the user opened mid-tour is left for the session's
    // shutdown, which keeps its unsaved changes in the recovery journal
    if demo_open && let Err(e) = app.session.execute("file.closeProject", json!({"force": true})) {
        log::warn!("closing the lesson's demo project: {e}");
    }
    restore_layout(app, home);
}

fn restore_layout(app: &mut FilmcraftApp, home: Home) {
    app.show_workspace(&home.workspace);
    app.ui.dock = home.dock;
}

fn invoke(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: Value) {
    if let Err(e) = crate::menus::invoke(app, ctx, id, params) {
        app.ui.status = e;
    }
}

/// The Learn panel: the two courses, their lessons with progress, Continue, Restart and Reset Demo.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let take_focus = std::mem::take(&mut app.learn_state.focus_panel);
    let mut run: Option<(&'static str, Value)> = None;
    let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(8.0)));
    egui::ScrollArea::vertical().id_salt("learn.panel").show(&mut ui, |ui| {
        ui.label(RichText::new(tl!("Learn FilmCraft")).strong().color(t.text));
        ui.add_space(4.0);
        let mut first: Option<egui::Response> = None;
        ui.horizontal(|ui| {
            for (session, id, label) in
                [(Session::Basic, "learn.session.basic", tl!("Basics")), (Session::Everything, "learn.session.everything", tl!("Everything"))]
            {
                let r = ui.selectable_label(app.learn_state.session == session, label);
                app.auto.add_response(id, &r, label);
                if r.clicked() {
                    app.learn_state.session = session;
                }
                first.get_or_insert(r);
            }
        });
        ui.add_space(4.0);
        let current = app.learn_state.progress.current.clone();
        let titles: Vec<(String, String)> = app.learn_state.lessons().iter().map(|l| (l.id.clone(), l.title.clone())).collect();
        if let Some((id, _)) = &current
            && let Some((_, title)) = titles.iter().find(|(l, _)| l == id)
        {
            let label = tlf!("Continue: {title}", title);
            let r = ui.button(&label);
            app.auto.add_response("learn.continue", &r, &label);
            if r.clicked() {
                run = Some(("learn.continue", json!({})));
            }
            if take_focus {
                r.request_focus();
            }
        } else if take_focus && let Some(r) = &first {
            r.request_focus();
        }
        // the tour's controls come before the lesson list, so a long list never hides them
        let running = app.learn.is_some();
        ui.horizontal(|ui| {
            let can_restart = running || current.is_some();
            let r = ui.add_enabled(can_restart, egui::Button::new(tl!("Restart lesson")));
            app.auto.add_response("learn.restart", &r, tl!("Restart lesson"));
            if r.clicked() {
                run = Some(("learn.restart", json!({})));
            }
            let r = ui.add_enabled(running, egui::Button::new(tl!("Reset demo project")));
            app.auto.add_response("learn.reset_demo", &r, tl!("Reset demo project"));
            if r.clicked() {
                run = Some(("learn.resetDemo", json!({})));
            }
            let r = ui.add_enabled(running, egui::Button::new(tl!("Exit tour")));
            app.auto.add_response("learn.exit", &r, tl!("Exit tour"));
            if r.clicked() {
                run = Some(("learn.exit", json!({})));
            }
        });
        ui.separator();
        let session = app.learn_state.session;
        let lessons: Vec<(String, String)> =
            app.learn_state.lessons().iter().filter(|l| l.session == session).map(|l| (l.id.clone(), l.title.clone())).collect();
        if lessons.is_empty() {
            ui.label(RichText::new(tl!("No lessons in this course yet.")).color(t.text_dim));
        }
        for (id, title) in lessons {
            // done is said in words, not by colour alone
            let label = if app.learn_state.progress.done.contains(&id) { tlf!("{title} (done)", title) } else { title.clone() };
            let r = ui.button(&label);
            app.auto.add_response(&format!("learn.lesson.{id}"), &r, &label);
            if r.clicked() {
                run = Some(("learn.start", json!({"lesson": id})));
            }
        }
    });
    if let Some((id, params)) = run {
        let ctx = ui.ctx().clone();
        invoke(app, &ctx, id, params);
    }
}

/// The first-launch notice: non-modal, with Start and Don't show again. Shown until dismissed,
/// while no tour runs and some lesson exists; only where progress can be remembered.
pub(crate) fn notice(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let s = &app.learn_state;
    let remembered = cfg!(target_arch = "wasm32") || s.dir.is_some();
    if !s.offer_notice || !remembered || s.progress.first_run_dismissed || s.notice_closed || s.home.is_some() || app.learn.is_some() {
        return;
    }
    let Some(first) = app.learn_state.lessons().iter().find(|l| l.session == Session::Basic).map(|l| l.id.clone()) else { return };
    let t = app.tokens;
    let take_focus = !app.learn_state.notice_focused && ctx.memory(|m| m.focused().is_none());
    let mut run: Option<(&'static str, Value)> = None;
    let drawn = egui::Window::new("learn.notice")
        .id(egui::Id::unique("learn.notice"))
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::RIGHT_BOTTOM, [-12.0, -32.0])
        .show(ctx, |ui| {
            let text = tl!("New to FilmCraft? Take the basics tour.");
            let body = ui.label(RichText::new(text).color(t.text));
            // a live region: the notice is read out without taking focus from the user's work
            if ui.ctx().has_accesskit_node(body.id) {
                ui.ctx().accesskit_node_builder(body.id, |node| node.set_live(egui::accesskit::Live::Polite));
            }
            ui.horizontal(|ui| {
                let start = ui.button(tl!("Start"));
                app.auto.add_response("learn.notice.start", &start, tl!("Start"));
                let dismiss = ui.button(tl!("Don't show again"));
                app.auto.add_response("learn.notice.dismiss", &dismiss, tl!("Don't show again"));
                if take_focus {
                    start.request_focus();
                }
                if start.clicked() {
                    run = Some(("learn.start", json!({"lesson": first})));
                } else if dismiss.clicked() {
                    run = Some(("learn.dismissNotice", json!({})));
                }
            });
        });
    if let Some(drawn) = drawn {
        app.auto.add("learn.notice", drawn.response.rect, tl!("New to FilmCraft? Take the basics tour."));
        if take_focus && !ctx.will_discard() {
            app.learn_state.notice_focused = true;
        }
    }
    if let Some((id, params)) = run {
        if id == "learn.start" {
            app.learn_state.notice_closed = true;
        }
        invoke(app, ctx, id, params);
    }
}
