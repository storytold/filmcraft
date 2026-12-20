//! EffectCraft projects opened from Import or from one Project item's Replace Footage… menu.
//! The existing command form owns focus, keyboard navigation, validation and cancellation.
//! The engine owns project reads, item creation, replacement and undo.
use super::command_forms::{self, Accepted, ActionDone, FormOwner};
use super::timeline::CompositionDrop;
use crate::FilmcraftApp;
use craft::host::{PickRequest, Picked};
use craft::ui::contract::{Bind, Politeness};
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::access::announce;
use filmcraft_engine::compositions::{self, Entry};
use filmcraft_project::{ItemId, MediaRef};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, OnceLock};

#[derive(Default)]
pub(crate) struct Queue {
    requests: VecDeque<Request>,
    open: bool,
}

#[derive(Clone)]
struct Request {
    project: Arc<()>,
    path: String,
    target: Target,
}

#[derive(Clone)]
enum Target {
    Import { bin: u64, placement: Option<CompositionDrop> },
    Replace { item: ItemId, stored: String, original: String, composition: Option<u64> },
}

fn ec_project(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|s| s.eq_ignore_ascii_case("ecproj"))
}

pub(crate) fn linked_project(path: &str) -> bool {
    compositions::available() && ec_project(path)
}

pub(super) fn queue_drop(app: &mut FilmcraftApp, path: &str, drop: CompositionDrop) -> bool {
    if !linked_project(path) || Path::new(path).is_dir() {
        return false;
    }
    let bin = app.import_bin().0;
    app.composition_picks.requests.push_back(Request {
        project: app.session.project_instance.clone(),
        path: path.to_owned(),
        target: Target::Import { bin, placement: Some(drop) },
    });
    true
}

pub(super) fn source(app: &FilmcraftApp, item: ItemId) -> Option<(&str, Option<u64>)> {
    let media = app.session.project.item(item)?.as_media()?;
    let MediaRef::File { path } = &media.media else { return None };
    linked_project(path).then_some((path, media.interpret.composition))
}

/// Ordinary files stay in the original import command. The first chosen EC file opens
/// first, and each form retains its own bin even when the selection changes.
pub(crate) fn queue_imports(app: &mut FilmcraftApp, mut paths: Vec<String>, bin: Option<u64>) -> Vec<String> {
    if !compositions::available() || !paths.iter().any(|path| ec_project(path)) {
        return paths;
    }
    let bin = bin.unwrap_or_else(|| app.import_bin().0);
    paths.retain(|path| {
        if !ec_project(path) || Path::new(path).is_dir() {
            return true;
        }
        app.composition_picks.requests.push_back(Request {
            project: app.session.project_instance.clone(),
            path: path.clone(),
            target: Target::Import { bin, placement: None },
        });
        false
    });
    paths
}

pub(super) fn replace(app: &mut FilmcraftApp, params: &Value) -> Option<Result<Value, String>> {
    let item = ItemId(params.get("item")?.as_u64()?);
    let (path, composition) = source(app, item)?;
    // A project may contain a relative or refused document path. Use the
    // same resolution as playback. Browse remains usable for a missing link.
    let resolved = app.session.media.follow(path).unwrap_or_default();
    let path = path.to_owned();
    app.composition_picks.requests.push_back(Request {
        project: app.session.project_instance.clone(),
        path: resolved.clone(),
        target: Target::Replace { item, stored: path, original: resolved, composition },
    });
    Some(Ok(json!({"dialog": "replaceFootage"})))
}

impl Request {
    fn current(&self, app: &FilmcraftApp) -> bool {
        Arc::ptr_eq(&self.project, &app.session.project_instance)
            && match &self.target {
                Target::Import { bin, placement } => {
                    app.session.project.root.find_bin(filmcraft_project::BinId(*bin)).is_some() && placement.as_ref().is_none_or(|drop| drop.current(app))
                }
                Target::Replace { item, stored, composition, .. } => source(app, *item) == Some((stored.as_str(), *composition)),
            }
    }

    fn key(&self) -> &'static str {
        match self.target {
            Target::Import { .. } => "importCompositions",
            Target::Replace { .. } => "replaceFootage",
        }
    }

    fn command(&self, entries: &[Entry], fields: &DialogFields) -> Option<(&'static str, Value)> {
        match self.target {
            Target::Import { bin, .. } => {
                let ids: Vec<_> = entries.iter().filter(|e| fields.bool(&format!("composition.{}", e.id)) == Some(true)).map(|e| e.id).collect();
                (!ids.is_empty()).then(|| ("media.importCompositions", json!({"path": self.path, "bin": bin, "compositions": ids})))
            }
            Target::Replace { item, .. } => {
                let id = fields.text("composition")?.parse::<u64>().ok()?;
                entries.iter().any(|e| e.id == id).then(|| ("media.replaceFootage", json!({"path": self.path, "item": item.0, "composition": id})))
            }
        }
    }
}

type Listing = Result<Vec<Entry>, String>;

struct Picker {
    request: Request,
    entries: Arc<OnceLock<Listing>>,
    confirm: Arc<OnceLock<compositions::Confirm>>,
    browse: Arc<OnceLock<String>>,
    announced: bool,
}

impl FormOwner for Picker {
    fn each_pass(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, _: &mut HostedParamDialog) -> ActionDone {
        if !self.request.current(app) {
            app.status(tl!("The project or footage changed. Select the footage again."));
            announce(ctx, &app.ui.status, Politeness::Polite);
            return ActionDone::Close;
        }
        if let Some(path) = self.browse.get() {
            app.composition_picks.requests.push_front(Request { path: path.clone(), ..self.request.clone() });
            return ActionDone::Close;
        }
        if !self.announced
            && let Some(result) = self.entries.get()
        {
            let message = match result {
                Err(error) => error.clone(),
                Ok(list) if list.is_empty() => tl!("No compositions available.").to_owned(),
                Ok(list) => tlf!("{count} compositions available.", count = list.len()),
            };
            announce(ctx, message, Politeness::Polite);
            self.announced = true;
        }
        ActionDone::Stay
    }

    fn action(&mut self, app: &mut FilmcraftApp, _: &mut HostedParamDialog, id: &str) -> ActionDone {
        if id == "browse" {
            let answer = self.browse.clone();
            let pick = PickRequest::open("import").filter(tl!("EffectCraft project"), &["ecproj"]);
            app.pick_ui(pick, move |app, picked| {
                if let Picked::Paths(paths) = picked
                    && let Some(path) = paths.first()
                {
                    if let Some(path) = path.to_str().filter(|s| ec_project(s)) {
                        let _ = answer.set(path.to_owned());
                    } else {
                        app.status(tl!("Choose an EffectCraft project (.ecproj)."));
                    }
                }
            });
        }
        ActionDone::Stay
    }

    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        if !self.request.current(app) || self.browse.get().is_some() {
            return Accepted::Refused(tl!("The project or footage changed. Select the footage again.").into());
        }
        let Some(Ok(entries)) = self.entries.get() else { return Accepted::Refused(tl!("No compositions available.").into()) };
        let Some((id, params)) = self.request.command(entries, &result.fields) else {
            return Accepted::Refused(tl!("Select a composition.").into());
        };
        if let Some(confirm) = self.confirm.get()
            && let Err(error) = confirm()
        {
            return Accepted::Refused(error);
        }
        match app.session.execute(id, params) {
            Ok(value) => {
                let message = match self.request.target {
                    Target::Import { placement, .. } => {
                        let items: Vec<_> = value["items"].as_array().into_iter().flatten().filter_map(Value::as_u64).map(ItemId).collect();
                        if let Some(drop) = placement {
                            drop.place(app, ctx, &items);
                        }
                        tlf!("Imported {count} composition(s).", count = items.len())
                    }
                    Target::Replace { .. } => tl!("Footage replaced.").to_owned(),
                };
                announce(ctx, message, Politeness::Polite);
                Accepted::Close
            }
            Err(error) => Accepted::Refused(error.to_string()),
        }
    }

    fn closed(&mut self, app: &mut FilmcraftApp, _: bool) {
        app.composition_picks.open = false;
    }
}

fn label(entry: &Entry) -> String {
    let title = if entry.folder.is_empty() { entry.name.clone() } else { format!("{} / {}", entry.folder, entry.name) };
    let kind = if entry.root { tl!("Root composition") } else { tl!("Nested composition") };
    tlf!(
        "{title} (#{id}) · {kind} · {w} × {h} · {fps} fps · {seconds} s",
        title,
        id = entry.id,
        kind,
        w = entry.width,
        h = entry.height,
        fps = entry.frame_rate.label(),
        seconds = format!("{:.3}", entry.duration.seconds())
    )
}

fn form<'a>(request: &Request, listing: Option<&Listing>, fields: &'a mut DialogFields) -> ParamDialog<'a> {
    let file = Param::read_only_text("project", tl!("EffectCraft project"), request.path.clone());
    let replacing = matches!(request.target, Target::Replace { .. });
    let mut rows = vec![if replacing { file.action("browse", tl!("Browse…")) } else { file }];
    let mut selected = false;
    let query = fields.text("search").unwrap_or_default().trim().to_lowercase();
    let matches = |e: &Entry| {
        query.is_empty()
            || e.name.to_lowercase().contains(&query)
            || e.folder.to_lowercase().contains(&query)
            || e.id.to_string() == query.trim_start_matches('#')
    };
    if let Some(Ok(entries)) = listing
        && entries.len() > 1
    {
        rows.push(Param::new("search", tl!("Search compositions"), ParamKind::text("")).not_remembered());
        if !entries.iter().any(matches) {
            rows.push(Param::content_line("noMatches", tl!("No matches. Selected compositions stay visible.")).full_width());
        }
    }
    match listing {
        None => rows.push(Param::content_line("loading", tl!("Reading compositions…")).full_width()),
        Some(Err(message)) => rows.push(Param::content_line("error", message.clone()).full_width()),
        Some(Ok(entries)) if entries.is_empty() => rows.push(Param::content_line("empty", tl!("No compositions available.")).full_width()),
        Some(Ok(entries)) => match &request.target {
            Target::Import { .. } => {
                for entry in entries {
                    let key = format!("composition.{}", entry.id);
                    if !matches(entry) && fields.bool(&key) != Some(true) {
                        continue;
                    }
                    if !fields.contains(&key) {
                        fields.set(&key, entries.len() == 1);
                    }
                    selected |= fields.bool(&key) == Some(true);
                    rows.push(Param::new(key, label(entry), ParamKind::bool(false)).full_width());
                }
            }
            Target::Replace { original, composition, .. } => {
                let current = composition.filter(|id| request.path == *original && entries.iter().any(|e| e.id == *id));
                if !fields.contains("composition")
                    && let Some(id) = current
                {
                    fields.set("composition", id.to_string());
                }
                let choice = fields.text("composition").and_then(|id| id.parse::<u64>().ok());
                let options: Vec<_> = entries.iter().filter(|e| Some(e.id) == choice || matches(e)).map(|e| (e.id.to_string(), label(e).into())).collect();
                if !options.is_empty() {
                    rows.push(Param::new("composition", tl!("Composition"), ParamKind::radio(options, None)).stacked_options().full_width());
                }
                selected = choice.is_some_and(|id| entries.iter().any(|e| e.id == id));
            }
        },
    }
    let (title, ok) = if replacing { (tl!("Replace Footage"), tl!("Replace")) } else { (tl!("Import Compositions"), tl!("Import")) };
    ParamDialog::command(request.key(), title, rows)
        .values(Bind::bound(fields))
        .ok_label(ok.into())
        .ok_enabled(selected)
        .shaped(command_forms::width(command_forms::MENU_DIALOG))
}

/// The bounded project read can take time on network storage. The worker never
/// owns editor state. A cancelled pick's late result cannot reach a later form.
pub(super) fn pump(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if app.composition_picks.open || app.pending_pick() {
        return;
    }
    while let Some(request) = app.composition_picks.requests.pop_front() {
        if !request.current(app) {
            app.status(tl!("The project or footage changed. Select the footage again."));
            announce(ctx, &app.ui.status, Politeness::Polite);
            continue;
        }
        let entries = Arc::new(OnceLock::new());
        let build = request.clone();
        let data = entries.clone();
        let dialog = HostedParamDialog::command(ctx, request.key(), DialogFields::new(), move |fields| form(&build, data.get(), fields));
        let path = request.path.clone();
        let confirm = Arc::default();
        let owner = Picker { request, entries: entries.clone(), confirm: Arc::clone(&confirm), browse: Arc::default(), announced: false };
        if let Err(e) = command_forms::open(app, ctx, dialog, Box::new(owner)) {
            app.status(e);
            continue;
        }
        app.composition_picks.open = true;
        if path.is_empty() {
            let _ = entries.set(Err(tl!("Choose an EffectCraft project (.ecproj).").into()));
            ctx.request_repaint();
            break;
        }
        let services = app.session.services.clone();
        let reply = entries.clone();
        let wake = ctx.clone();
        if let Err(e) = std::thread::Builder::new().name("composition-list".into()).spawn(move || {
            let result = compositions::list_for_picker(Path::new(&path), services.as_ref())
                .map(|compositions::Selection { mut entries, confirm: ask }| {
                    if let Some(ask) = ask {
                        let _ = confirm.set(ask);
                    }
                    entries.sort_by_key(|e| !e.root);
                    entries
                })
                .map_err(|e| e.to_string());
            let _ = reply.set(result);
            wake.request_repaint();
        }) {
            let _ = entries.set(Err(e.to_string()));
        }
        ctx.request_repaint();
        break;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_time::{FrameRate, Tick};

    fn entries() -> Vec<Entry> {
        [31, 8]
            .into_iter()
            .map(|id| Entry {
                id,
                name: "Title".into(),
                folder: "Graphics".into(),
                width: 1920,
                height: 1080,
                duration: Tick::from_seconds_f64(3.0),
                frame_rate: FrameRate::FPS_24,
                par: (1, 1),
                has_audio: false,
                root: true,
            })
            .collect()
    }

    #[test]
    fn pending_import_does_not_target_a_removed_bin_or_a_reopened_project() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        let bin = app.session.execute("file.newBin", json!({"name":"Titles"})).unwrap()["bin"].as_u64().unwrap();
        let mut request =
            Request { project: app.session.project_instance.clone(), path: "titles.ecproj".into(), target: Target::Import { bin, placement: None } };
        assert!(request.current(&app));
        app.session.undo();
        assert!(!request.current(&app));
        request.target = Target::Import { bin: app.session.project.root.id.0, placement: None };
        assert!(request.current(&app));
        // Discard the unsaved scratch project, including its redo history.
        app.session.execute("file.openDemoProject", json!({"force":true})).unwrap();
        assert!(!request.current(&app));
    }

    #[test]
    fn import_keeps_same_named_choices_distinct_and_ignores_stale_ids() {
        let request = Request { project: Arc::new(()), path: "titles.ecproj".into(), target: Target::Import { bin: 7, placement: None } };
        let catalog = entries();
        let mut fields = DialogFields::new();
        assert!(request.command(&catalog, &fields).is_none());
        fields.set("composition.8", true);
        fields.set("composition.31", true);
        fields.set("composition.999", true);
        let (_, params) = request.command(&catalog, &fields).unwrap();
        assert_eq!(params["bin"], 7);
        assert_eq!(params["compositions"], json!([31, 8]));
    }

    #[test]
    fn replacing_another_project_never_reuses_a_coincident_id() {
        let mut request = Request {
            project: Arc::new(()),
            path: "/shots/old.ecproj".into(),
            target: Target::Replace { item: ItemId(42), stored: "old.ecproj".into(), original: "/shots/old.ecproj".into(), composition: Some(8) },
        };
        let list = Ok(entries());
        let mut first = DialogFields::new();
        let _ = form(&request, Some(&list), &mut first);
        assert_eq!(first.text("composition"), Some("8"));
        request.path = "new.ecproj".into();
        let mut next = DialogFields::new();
        let _ = form(&request, Some(&list), &mut next);
        assert!(request.command(&entries(), &next).is_none());
        next.set("composition", "31");
        let (_, params) = request.command(&entries(), &next).unwrap();
        assert_eq!(params, json!({"item":42, "path":"new.ecproj", "composition":31}));
    }

    #[test]
    fn import_exposes_distinct_choices_and_escape_cancels_the_selection() {
        use egui_kittest::kittest::Queryable as _;
        let request = Request { project: Arc::new(()), path: "titles.ecproj".into(), target: Target::Import { bin: 1, placement: None } };
        let list = Ok(entries());
        let mut harness = egui_kittest::Harness::builder().with_size(egui::vec2(1100., 720.)).build_ui_state(
            move |ui, state: &mut Option<DialogFields>| {
                if let Some(fields) = state {
                    let output = form(&request, Some(&list), fields).show(ui);
                    if output.closed.is_some() {
                        assert!(output.result.is_none());
                        *state = None;
                    }
                }
            },
            None,
        );
        crate::framework::install_headless(&harness.ctx);
        harness.ctx.global_style_mut(|style| style.animation_time = 0.);
        *harness.state_mut() = Some(DialogFields::new());
        for _ in 0..4 {
            harness.step();
        }
        for entry in entries() {
            harness.get_by_label(&label(&entry)).click();
            harness.step();
            harness.step();
        }
        let fields = harness.state().as_ref().unwrap();
        assert_eq!(fields.bool("composition.31"), Some(true));
        assert_eq!(fields.bool("composition.8"), Some(true));
        harness.key_press(egui::Key::Escape);
        harness.step();
        harness.step();
        assert!(harness.state().is_none());
    }
}
