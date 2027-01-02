//! The question before an export the window starts (the Export page, the queue, Quick Export) replaces a file: as it is
//! started or queued, again as the queue starts, and when the queue stops before an export that would replace a file
//! made or changed since. An export started by command does not ask.
//!
//! What an export the window started says about itself (its warnings) is shown in a window until it is closed. A command
//! answers with its warnings and opens nothing.
//!
//! Automation ids: `export.replace.ok`, `export.replace.cancel`, `export.warnings.close`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use craft::ui::dialog::{DialogId, DialogResult, Prompt, PromptChoice, StandardPrompt};
use craft::ui::sections::{DialogRole, FooterButton};
use filmcraft_engine::export_tools::{QueueStatus, RENAMED_WARNING, ReplacedFile, SINGLE_FRAME_WARNING, queue_replaces};
use serde_json::{Value, json};

use crate::FilmcraftApp;

/// The most files one question lists after the first: enough for a 5.1 OP-Atom export with its caption file.
const NAMED: usize = 7;

/// The most warnings the window lists; the Events panel has all of them.
const TOLD: usize = 6;

/// An export of the window whose warnings are still to come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Followed {
    Job(u64),
    Queued(u64),
}

/// What an export said about itself: the file and one warning.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExportWarning {
    pub file: String,
    pub warning: String,
}

/// An export command of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Start {
    /// The Export page's Export button.
    Export,
    /// The Export page's Send to Queue.
    Queue,
    Quick,
}

/// What Replace does.
enum Asked {
    /// Starts an export, which replaces these files.
    Export(Start, Value, HashSet<ReplacedFile>),
    /// Runs a command that starts the queue, in which these exports replace these files.
    Queue(&'static str, Value, Vec<(u64, HashSet<ReplacedFile>)>),
}

#[derive(Default)]
pub(crate) struct ExportAsk {
    question: Option<(DialogId, Asked)>,
    followed: Vec<Followed>,
    /// The warnings window is open.
    telling: bool,
    /// The files each queued export may replace, as they were when the user agreed: another file under the name of one is
    /// asked about again.
    agreed: HashMap<u64, HashSet<ReplacedFile>>,
    /// The queue stopped before an export that would replace a file not asked about ([`filmcraft_engine::Event::ExportQueueHeld`]).
    pub(crate) held: bool,
}

/// Starts an export, or first asks when it would replace a file not `agreed` to: the save dialog or this question has
/// asked about those, as they were then.
pub(crate) fn start(app: &mut FilmcraftApp, ctx: &egui::Context, start: Start, mut params: Value, agreed: &HashSet<ReplacedFile>) {
    // the sequence asked about is the one exported, whichever is active when the question is answered
    if params.get("sequence").is_none()
        && let Some(sequence) = app.session.state.active_sequence
    {
        params["sequence"] = json!(sequence.0);
    }
    // the engine knows what it will write; an export it refuses says why as it is run
    let mut check = params.clone();
    check["checkFiles"] = json!(true);
    // a name another queued export writes gets a number in the queue
    check["queued"] = json!(start == Start::Queue);
    let resolved = app.session.execute("export.resolve", check).unwrap_or_default();
    let path = resolved["settings"]["path"].as_str().unwrap_or_default();
    let names = resolved["replaces"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned);
    let files = ReplacedFile::beside(&app.session, path, names);
    let open: Vec<_> = files.iter().filter(|file| !agreed.contains(*file)).cloned().collect();
    let files = files.into_iter().collect();
    if open.is_empty() {
        run(app, start, params, files);
    } else {
        ask(app, ctx, &open, Asked::Export(start, params, files));
    }
}

/// Runs `command`, which starts the queue (Start, or Retry of a row), or first asks when an export in it would replace a
/// file made while it waited, or since the user agreed to replace the one of its name.
pub(super) fn start_queue(app: &mut FilmcraftApp, ctx: &egui::Context, command: &'static str, params: Value) {
    let queue = &app.session.export_queue.items;
    app.export_ask.agreed.retain(|id, _| queue.iter().any(|item| item.id == *id));
    let replaces = queue_replaces(&app.session, params["id"].as_u64());
    let (mut files, mut seen) = (Vec::new(), HashSet::new());
    for (id, replaced) in &replaces {
        let agreed = app.export_ask.agreed.get(id);
        for file in replaced.iter().filter(|file| !agreed.is_some_and(|agreed| agreed.contains(file))) {
            // two exports may write one caption file
            if seen.insert(file.clone()) {
                files.push(file.clone());
            }
        }
    }
    if files.is_empty() {
        // the queue stops before an export whose files change from these
        let mut params = params;
        params["asked"] = json!(true);
        let retried = params["id"].as_u64().filter(|_| command == "export.queue.retry");
        if let Some(id) = retried {
            follow(app, Followed::Queued(id));
        }
        let reply = super::queue::run(app, command, params);
        // a retry can give its export another name
        if let Some(reply) = reply
            && let Some(id) = retried
        {
            let path = app.session.export_queue.items.iter().find(|item| item.id == id).map(|item| item.settings.path.clone());
            let warnings = reply["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
            tell(app, &file_name(path.as_deref().unwrap_or_default()), warnings);
        }
    } else {
        let replaces = replaces.into_iter().map(|(id, files)| (id, files.into_iter().collect())).collect();
        ask(app, ctx, &files, Asked::Queue(command, params, replaces));
    }
}

/// Opens the question about replacing `files`. Cancel is the default answer (Enter), as Escape is.
fn ask(app: &mut FilmcraftApp, ctx: &egui::Context, files: &[ReplacedFile], asked: Asked) {
    let [first, more @ ..] = files else { return };
    let folder = |file: &ReplacedFile| Path::new(&file.path).parent().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default();
    let name = |file: &ReplacedFile| Path::new(&file.path).file_name().map_or_else(|| file.path.clone(), |name| name.to_string_lossy().into_owned());
    let mut prompt = StandardPrompt::replace_file(name(first), None)
        .paragraph(tlf!("Folder: {folder}", folder = folder(first)))
        .default_choice(PromptChoice::Cancel)
        .automation_key("export.replace");
    if !more.is_empty() {
        // names alone would not tell files of other folders apart
        let one_folder = more.iter().all(|file| folder(file) == folder(first));
        let shown = more.iter().take(NAMED).map(|file| if one_folder { name(file) } else { file.path.clone() });
        let mut names = shown.collect::<Vec<_>>().join(", ");
        if let count @ 1.. = more.len().saturating_sub(NAMED) {
            names = tlf!("{names} and {more} more", names, more = count);
        }
        prompt = prompt.paragraph(tlf!("These files are replaced too: {names}", names));
    }
    let id = super::super::dialogs::host(ctx).with(|host| host.open(prompt.instance("export.replace")));
    app.export_ask.question = Some((id, asked));
}

/// Starts the export. `agreed` are the files the user agreed to replace.
fn run(app: &mut FilmcraftApp, start: Start, mut params: Value, agreed: HashSet<ReplacedFile>) {
    if start == Start::Queue {
        params["asked"] = json!(true);
    }
    let command = match start {
        Start::Export => "file.exportMedia",
        Start::Queue => "export.queue.add",
        Start::Quick => "export.quick",
    };
    match app.session.execute(command, params) {
        Ok(reply) => {
            let path = reply["path"].as_str().unwrap_or_default();
            app.ui.status = match start {
                Start::Export => tlf!("Exporting {path}", path),
                Start::Queue => tl!("Added to the export queue").into(),
                Start::Quick => tlf!("Quick Export: {path}", path),
            };
            let queued = reply["added"][0].as_u64();
            if let Some(id) = queued {
                app.export_ask.agreed.insert(id, agreed);
            }
            let queued_path = queued.and_then(|id| app.session.export_queue.items.iter().find(|item| item.id == id)).map(|item| item.settings.path.clone());
            let file = file_name(queued_path.as_deref().unwrap_or(path));
            // the Export page itself warns of a range of one frame
            let warnings = reply["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str);
            let warnings = warnings.filter(|warning| start == Start::Quick || *warning != SINGLE_FRAME_WARNING).map(str::to_owned).collect();
            tell(app, &file, warnings);
            if let Some(job) = reply["job"].as_u64() {
                follow(app, Followed::Job(job));
            }
            for id in reply["added"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
                follow(app, Followed::Queued(id));
            }
        }
        Err(error) => app.ui.status = error.to_string(),
    }
}

fn file_name(path: &str) -> String {
    Path::new(path).file_name().map_or_else(|| path.to_owned(), |name| name.to_string_lossy().into_owned())
}

fn follow(app: &mut FilmcraftApp, export: Followed) {
    if !app.export_ask.followed.contains(&export) {
        app.export_ask.followed.push(export);
    }
}

fn tell(app: &mut FilmcraftApp, file: &str, warnings: Vec<String>) {
    app.ui.export_warnings.extend(warnings.into_iter().map(|warning| ExportWarning { file: file.to_owned(), warning: warning_text(&warning) }));
}

/// An engine warning in the interface language. The range and the queue's name are told in the window's words: the
/// engine's name its command parameters.
fn warning_text(warning: &str) -> String {
    match warning {
        SINGLE_FRAME_WARNING => tl!("Only 1 frame is exported: the In and Out points are that close.").to_owned(),
        RENAMED_WARNING => tl!("Another export in the queue has the name you chose, so this one got a number. Both are kept.").to_owned(),
        other => crate::i18n::t(other).to_owned(),
    }
}

/// The file and the warnings of an export that has ended, `None` while it waits or runs. One that is gone or was
/// cancelled has none.
fn ended(app: &FilmcraftApp, export: Followed) -> Option<(String, Vec<String>)> {
    let nothing = Some(Default::default());
    let (id, file) = match export {
        Followed::Job(id) => (id, None),
        Followed::Queued(id) => {
            let Some(item) = app.session.export_queue.items.iter().find(|item| item.id == id) else { return nothing };
            match item.status {
                QueueStatus::Ready | QueueStatus::Encoding => return None,
                QueueStatus::Cancelled => return nothing,
                _ => {}
            }
            let Some(job) = item.job else { return nothing };
            (job, Some(file_name(&item.settings.path)))
        }
    };
    let Some(job) = app.session.jobs.iter().find(|job| job.id == id) else { return nothing };
    let result = job.result.lock().unwrap_or_else(|e| e.into_inner());
    let warnings = match result.as_ref()? {
        Ok(report) => report.warnings.clone(),
        Err(reason) if reason == crate::jobs::CANCELLED => return nothing,
        Err(_) => job.progress.warnings.lock().unwrap_or_else(|e| e.into_inner()).clone(),
    };
    Some((file.unwrap_or_else(|| crate::i18n::t(&job.label).to_owned()), warnings))
}

/// The window listing what the exports said about themselves, until Close or Escape. It does not open while the mouse is
/// held down, as an export can end in the middle of a drag; once open it stays for the press on its button.
pub(crate) fn show_warnings(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let told = &app.ui.export_warnings;
    if told.is_empty() || !app.export_ask.telling && ui.input(|input| input.pointer.any_down()) {
        return;
    }
    app.export_ask.telling = true;
    let mut lines: Vec<String> = told.iter().take(TOLD).map(|told| format!("{}: {}", told.file, told.warning)).collect();
    if let more @ 1.. = told.len().saturating_sub(TOLD) {
        lines.push(tlf!("and {more} more, in the Events panel", more));
    }
    let mut still_open = true;
    let prompt = Prompt::new(tl!("Export Warnings"), tl!("Not everything about these exports is as you may expect:"))
        .lines(lines.into_iter().map(Into::into))
        .automation_key("export.warnings")
        .opened(craft::ui::contract::Bind::bound(&mut still_open))
        .answers([FooterButton::new(tl!("Close"), DialogRole::Cancel).key("close")]);
    let answer = craft::ui::runtime::env::with_env(ui, super::super::dialogs::small_window, |ui| prompt.show(ui));
    if answer.picked.is_some() || answer.closed.is_some() || !still_open {
        app.ui.export_warnings.clear();
        app.export_ask.telling = false;
    }
}

/// Every frame: collects the warnings of the exports that ended, and acts on the answer to the question. Replace looks again: a file made or changed while the question was
/// open is asked about in turn. Asks when the queue has stopped before an export, and Replace starts it again.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    for export in std::mem::take(&mut app.export_ask.followed) {
        match ended(app, export) {
            None => app.export_ask.followed.push(export),
            Some((file, warnings)) => tell(app, &file, warnings),
        }
    }
    if app.export_ask.held && app.export_ask.question.is_none() {
        app.export_ask.held = false;
        start_queue(app, ctx, "export.queue.start", json!({}));
    }
    let Some((id, _)) = &app.export_ask.question else { return };
    let Some(answer) = super::super::dialogs::host(ctx).with(|host| host.take_by_id::<StandardPrompt>(*id)) else { return };
    let Some((_, asked)) = app.export_ask.question.take() else { return };
    let replace = matches!(answer, DialogResult::Ok(answer) if answer.choice == PromptChoice::Proceed);
    match asked {
        Asked::Export(start, params, files) if replace => self::start(app, ctx, start, params, &files),
        // back to where the name can be changed
        Asked::Export(Start::Quick, ..) => app.ui.export.quick_open = true,
        Asked::Queue(command, params, files) if replace => {
            app.export_ask.agreed.extend(files);
            start_queue(app, ctx, command, params);
        }
        Asked::Export(..) | Asked::Queue(..) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_engine::{Job, JobKind};

    /// The warnings an export ends with are shown once, also those of one that failed; not those of a cancelled one.
    #[test]
    fn an_export_the_window_started_tells_its_warnings_as_it_ends() {
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        let warned = |text: &str| vec![text.to_owned()];
        for id in 1..=4 {
            app.session.jobs.push(Job::new(id, format!("Export {id}.mp4"), JobKind::Export));
        }
        app.export_ask.followed = vec![Followed::Job(1), Followed::Job(2), Followed::Job(3)];
        poll(&mut app, &ctx);
        assert!(app.ui.export_warnings.is_empty(), "they run");
        let report = |text| Ok(filmcraft_engine::export::Report { warnings: warned(text), ..Default::default() });
        let end = |app: &FilmcraftApp, at: usize, result| *app.session.jobs[at].result.lock().unwrap() = Some(result);
        end(&app, 0, report("software encoder"));
        *app.session.jobs[1].progress.warnings.lock().unwrap() = warned("before it failed");
        end(&app, 1, Err("disk full".to_owned()));
        *app.session.jobs[2].progress.warnings.lock().unwrap() = warned("before it was cancelled");
        end(&app, 2, Err(crate::jobs::CANCELLED.to_owned()));
        end(&app, 3, report("a command started this one"));
        for _ in 0..2 {
            poll(&mut app, &ctx);
        }
        let told: Vec<_> = app.ui.export_warnings.iter().map(|told| told.warning.as_str()).collect();
        assert_eq!(told, ["software encoder", "before it failed"]);
    }
}
