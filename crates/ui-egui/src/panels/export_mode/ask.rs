//! The question before an export the window starts (the Export page, the queue, Quick Export) replaces a file: as it is
//! started or queued, again as the queue starts, and when the queue stops before an export that would replace a file
//! made or changed since. An export started by command does not ask.
//!
//! Automation ids: `export.replace.ok`, `export.replace.cancel`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use craft::ui::dialog::{DialogId, DialogResult, PromptChoice, StandardPrompt};
use filmcraft_engine::export_tools::{ReplacedFile, queue_replaces};
use serde_json::{Value, json};

use crate::FilmcraftApp;

/// The most files one question lists after the first: enough for a 5.1 OP-Atom export with its caption file.
const NAMED: usize = 7;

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
        super::queue::run(app, command, params);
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
            if let Some(id) = reply["added"][0].as_u64() {
                app.export_ask.agreed.insert(id, agreed);
            }
        }
        Err(error) => app.ui.status = error.to_string(),
    }
}

/// Every frame: acts on the answer to the question. Replace looks again: a file made or changed while the question was
/// open is asked about in turn. Asks when the queue has stopped before an export, and Replace starts it again.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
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
