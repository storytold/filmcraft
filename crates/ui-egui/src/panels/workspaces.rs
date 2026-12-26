//! Window ▸ Workspaces, like Premiere: the built-in and the user's own workspaces in one
//! alphabetical list, then Reset to Saved Layout, Save Changes to this Workspace, Save as New
//! Workspace… and Edit Workspaces… (rename, delete). Saved layouts live in `workspaces.json` beside the
//! preferences file. A built-in workspace can be changed and reset but not deleted or renamed;
//! deleting its saved changes brings back the original. The workspaces are the app's
//! `WorkspaceSet`; its two dialogs run on the window's dialog host.

use craft::behavior::dock::{WorkspaceChrome, WorkspaceError, WorkspaceKeeps};
use craft::ui::contract::{Bind, cancel_rename};
use craft::ui::dialog::{DialogId, DialogResult, DialogStack, FieldRefusal, StackDialog, dialog_id};
use craft::ui::patterns::dock::{HostedNewWorkspace, NewWorkspace};
use craft::ui::patterns::form_dialogs::{
    ActionEnabled, ListManager, ListManagerAction, ListManagerChoice, ListManagerEntry, ListManagerLayout, ListManagerWords,
};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::{self, PanelKind, is_builtin, slug};

/// Command ids under `window.workspace.` that are not workspace names.
const ACTIONS: [&str; 6] = ["reset", "saveChanges", "saveAs", "edit", "rename", "delete"];

/// The key of the Edit Workspaces dialog on the host.
const EDIT_KEY: &str = "workspace.edit";

/// `window.workspace.*`: switch (`window.workspace.<name>`), `reset`, `saveChanges`,
/// `saveAs {name?}`, `edit`, `rename {from, to}`, `delete {name}`. An exact `id` can replace `from` or `name` for edits.
pub fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    let ws = id.strip_prefix("window.workspace.")?;
    let arg = |k: &str| params.get(k).and_then(Value::as_str).map(str::to_string);
    let r = match ws {
        "reset" => {
            let n = app.ui.workspace.clone();
            app.forget_remembered_layout(&n).map(|()| json!({"workspace": n}))
        }
        "saveChanges" => save_changes(app, ctx),
        "saveAs" => match arg("name") {
            Some(n) => save_new(app, ctx, &n, WorkspaceKeeps::NONE, false),
            None => open_new(app, ctx),
        },
        "edit" => open_edit(app, ctx),
        "rename" => command_target(app, params, "from", "id").and_then(|id| rename(app, ctx, &id, &arg("to").unwrap_or_default())),
        "delete" => command_target(app, params, "name", "id").and_then(|id| remove(app, ctx, &id)),
        key => match dock::names(&app.workspaces).into_iter().find(|n| slug(n) == key) {
            Some(n) => {
                app.set_workspace(&n);
                Ok(json!({"workspace": n}))
            }
            None => Err(format!("unknown workspace `{key}`")),
        },
    };
    Some(r)
}

/// Older scripts pass a name or an ID in `workspace`, `from` or `name`. Keep the original
/// built-in precedence even when a saved name exactly matches that ID.
pub(crate) fn command_target(app: &FilmcraftApp, params: &Value, field: &str, id_field: &str) -> Result<String, String> {
    let set = &app.workspaces;
    if let Some(id) = params.get(id_field) {
        if params.get(field).is_some() {
            return Err(format!("specify only one of `{id_field}` and `{field}`"));
        }
        let id = id.as_str().ok_or("workspace id must be text")?;
        return set.find(id).map(|w| w.id.clone()).ok_or_else(|| format!("unknown workspace id `{id}`"));
    }
    let query = params.get(field).and_then(Value::as_str).filter(|q| !q.trim().is_empty()).ok_or_else(|| format!("missing workspace `{field}`"))?;
    let key = slug(query);
    let mut matches = set.builtin.iter().chain(&set.saved).filter(|w| w.id == query || slug(&w.name) == key);
    let first = matches.next().ok_or_else(|| format!("unknown workspace `{query}`"))?;
    if !is_builtin(&first.name) && matches.next().is_some() {
        return Err(format!("ambiguous workspace `{query}`, specify its exact `{id_field}`"));
    }
    Ok(first.id.clone())
}

/// Why the set refused an edit.
fn refusal(error: &WorkspaceError) -> String {
    match error {
        WorkspaceError::UnknownId => "unknown workspace".into(),
        WorkspaceError::NameTaken => "a workspace with that name already exists".into(),
        WorkspaceError::EmptyName => "the workspace needs a name".into(),
        WorkspaceError::BuiltinKeepsName => "a built-in workspace keeps its name".into(),
        _ => "the workspace change was refused".into(),
    }
}

/// Save the layout in use as the current workspace's layout.
fn save_changes(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    app.sync_live();
    app.workspaces.save_changes(&app.dock_live).map_err(|e| refusal(&e))?;
    refresh_edit(app, ctx, Change::Workspaces);
    app.set_workspaces()?;
    Ok(json!({"saved": app.ui.workspace}))
}

/// A trimmed new workspace name, or why it can't be used. `replace` lets through the name of the saved workspace
/// the set's save replaces (New Workspace's OK replaces it); a built-in's never passes. Nor does a name whose menu
/// command (`window.workspace.<slug>`) is another workspace's: both rows would run the one command.
fn new_name(app: &FilmcraftApp, name: &str, replace: bool) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("the workspace needs a name".into());
    }
    if ACTIONS.iter().any(|a| a.eq_ignore_ascii_case(&slug(name))) {
        return Err(format!("`{name}` can't be used as a workspace name"));
    }
    let set = &app.workspaces;
    let taken = |n: &str| format!("a workspace named `{n}` already exists");
    // the save's own test of the name: the built-ins are never replaced, a saved workspace in any case is
    let replaced = match set.check_name(name) {
        Ok((_, replaced)) => replaced.map(str::to_owned),
        Err(_) => return Err(taken(&dock::find(set, name).unwrap_or_else(|| name.to_owned()))),
    };
    if let Some(id) = &replaced
        && !replace
    {
        return Err(taken(set.find(id).map_or(name, |w| w.name.as_str())));
    }
    let key = slug(name);
    if let Some(other) = set.builtin.iter().chain(&set.saved).find(|w| slug(&w.name) == key && Some(&w.id) != replaced.as_ref()) {
        return Err(taken(&other.name));
    }
    Ok(name.to_string())
}

/// Save the layout in use under a new name and make it the current workspace.
fn save_new(app: &mut FilmcraftApp, ctx: &egui::Context, name: &str, keeps: WorkspaceKeeps, replace: bool) -> Result<Value, String> {
    let name = new_name(app, name, replace)?;
    app.sync_live();
    let live = (*app.dock_live).clone();
    app.workspaces.save(&name, live, WorkspaceChrome::default(), keeps).map_err(|e| refusal(&e))?;
    app.ui.workspace = name.clone();
    refresh_edit(app, ctx, Change::Workspaces);
    app.set_workspaces()?;
    Ok(json!({"saved": name, "workspace": name}))
}

/// Rename the saved workspace `id`.
fn rename(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, to: &str) -> Result<Value, String> {
    let Some(from) = app.workspaces.find(id).map(|w| w.name.clone()) else {
        return Err("unknown workspace".into());
    };
    if is_builtin(&from) {
        return Err(format!("`{from}` is a built-in workspace and keeps its name"));
    }
    let to = new_name(app, to, false)?;
    // a rename the file could not take is undone, so it does not reach the file with a later save
    let before = (app.workspaces.clone(), app.ui.workspace.clone());
    app.workspaces.rename(id, &to).map_err(|e| refusal(&e))?;
    if app.ui.workspace == from {
        app.ui.workspace = to.clone();
    }
    if let Err(e) = app.set_workspaces() {
        (app.workspaces, app.ui.workspace) = before;
        return Err(e);
    }
    refresh_edit(app, ctx, Change::Workspaces);
    Ok(json!({"renamed": from, "to": to}))
}

/// Delete a user workspace; on a built-in, drop its saved changes (back to the original).
fn remove(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str) -> Result<Value, String> {
    let Some(name) = app.workspaces.find(id).map(|w| w.name.clone()) else {
        return Err("unknown workspace".into());
    };
    let was_current = app.workspaces.current == id;
    let builtin = is_builtin(&name);
    app.sync_live();
    let live = std::sync::Arc::make_mut(&mut app.dock_live);
    if builtin {
        app.workspaces.restore_original(id, live).map_err(|_| format!("`{name}` is a built-in workspace and can't be deleted"))?;
    } else {
        app.workspaces.delete_live(id, live).map_err(|e| refusal(&e))?;
    }
    if was_current {
        app.show_current_workspace();
    }
    refresh_edit(app, ctx, Change::Workspaces);
    app.set_workspaces()?;
    Ok(if builtin { json!({"restored": name}) } else { json!({"deleted": name}) })
}

/// Open New Workspace on the window's dialog host.
fn open_new(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let mut value = NewWorkspace::default();
    value.name = tl!("Untitled Workspace").into();
    open_new_with(app, ctx, value);
    Ok(json!({"dialog": "saveWorkspace"}))
}

/// The key of the saved workspaces New Workspace checked its name against when it opened.
fn offered_key() -> egui::Id {
    egui::Id::unique("filmcraft.newWorkspace.saved")
}

/// Open New Workspace with `value` over the workspaces as they are now. The dialog says OK replaces a saved
/// workspace of its name, and [`dialogs`] replaces only those it said so of.
fn open_new_with(app: &FilmcraftApp, ctx: &egui::Context, value: NewWorkspace) {
    let dialog = HostedNewWorkspace::new(&app.workspaces).offered(WorkspaceKeeps::NONE).value(value).automation_key("workspaces.save");
    if super::dialogs::host(ctx).with(|host| host.open_unless_open(dialog).is_ok()) {
        let saved: Vec<String> = app.workspaces.saved.iter().map(|w| w.id.clone()).collect();
        ctx.data_mut(|d| d.insert_temp(offered_key(), saved));
    }
}

/// Whether New Workspace's answer `name` replaces a saved workspace the dialog did not know of when it opened (saved
/// since by a script): OK never decided to replace that one.
fn replaces_unseen(app: &FilmcraftApp, ctx: &egui::Context, name: &str) -> bool {
    let seen: Vec<String> = ctx.data(|d| d.get_temp(offered_key())).unwrap_or_default();
    app.workspaces.check_name(name).ok().and_then(|(_, replaced)| replaced).is_some_and(|id| !seen.iter().any(|s| s == id))
}

const SAVED: u32 = 1;
const OVERRIDDEN: u32 = 2;

/// A saved name can also be another row's ID or translated title. Keep IDs
/// separate so automation can always address either row.
struct EditWorkspaces {
    entries: Vec<ListManagerEntry>,
    names: std::collections::HashMap<String, String>,
    actions: Vec<ListManagerAction>,
    selected: Option<String>,
    name: String,
    open: bool,
    choice: Option<ListManagerChoice>,
    rows_id: Option<egui::Id>,
}

impl EditWorkspaces {
    fn new(app: &FilmcraftApp) -> Self {
        let words = crate::i18n::dialog_words::<ListManagerWords>();
        let rename = ListManagerAction::rename(&words).kind(SAVED);
        let delete = ListManagerAction::delete(&words).kind(SAVED);
        let restore = ListManagerAction::new("restoreOriginal", tl!("Restore Original"), ActionEnabled::on_entry_of_kind(OVERRIDDEN)).keeps_open();
        let actions = vec![rename, delete.or(restore)];
        let listed = app.workspaces.listed();
        // A canonical name wins over a translated title.
        let titles = listed.iter().map(|w| (w.title().to_owned(), w.id.clone()));
        let names = titles.chain(listed.iter().map(|w| (w.name.clone(), w.id.clone()))).collect();
        let entries = listed
            .into_iter()
            .map(|w| {
                let row = ListManagerEntry::new(w.id.clone(), w.title().to_owned());
                if app.workspaces.saved.iter().any(|saved| saved.id == w.id) {
                    row.kind(SAVED)
                } else if app.workspaces.overrides.contains_key(&w.id) {
                    row.kind(OVERRIDDEN)
                } else {
                    row
                }
            })
            .collect();
        Self { entries, names, actions, selected: None, name: String::new(), open: true, choice: None, rows_id: None }
    }

    fn select(&mut self, id: &str) -> bool {
        let Some(row) = self.entries.iter().find(|row| row.id == id) else { return false };
        self.selected = Some(row.id.clone());
        self.name.clone_from(&row.name);
        true
    }
}

impl StackDialog for EditWorkspaces {
    type Result = ListManagerChoice;
    fn id(&self) -> DialogId {
        dialog_id(EDIT_KEY)
    }
    fn key(&self) -> Option<&str> {
        Some(EDIT_KEY)
    }
    fn show(&mut self, ui: &mut egui::Ui, _: &DialogStack) -> Option<DialogResult<Self::Result>> {
        // ListManager keys its inline editor by row position in this collection.
        self.rows_id = Some(ui.scope_id().with("list-manager-rows"));
        let shown = ListManager::new(tl!("Edit Workspaces"), tl!("Name"), &self.entries[..], &self.actions[..])
            .name_box(Bind::bound(&mut self.name))
            .opened(Bind::bound(&mut self.open))
            .independent_selection(true)
            .selected_entry(Bind::bound(&mut self.selected))
            .automation_key("workspaces.edit")
            .cancel_label(tl!("Close"))
            .layout(ListManagerLayout::Stacked)
            .show(ui);
        if shown.closed.is_some() {
            return Some(shown.choice.map_or(DialogResult::Cancel, DialogResult::Ok));
        }
        if shown.choice.is_some() {
            self.choice = shown.choice;
        }
        None
    }
    fn json_fields(&self) -> Option<Value> {
        let entries: Vec<_> = self.entries.iter().map(|e| json!({"id": e.id, "name": e.name})).collect();
        Some(json!({"name":self.name,"entries":entries}))
    }
    fn set_json_field(&mut self, _: &egui::Context, field: &str, value: Value) -> Result<(), String> {
        match field {
            "entries" => return Err(FieldRefusal::ReadOnly.message(field)),
            "id" | "name" => {}
            _ => return Err(FieldRefusal::Unknown.message(field)),
        }
        let key = value.as_str().ok_or_else(|| format!("workspace {field} must be text"))?;
        // Older clients supplied an ID in the name field.
        let id = if field == "name" { self.names.get(key).cloned() } else { None };
        if !self.select(id.as_deref().unwrap_or(key)) {
            return Err(format!("unknown workspace {field} `{key}`"));
        }
        Ok(())
    }
}

pub(crate) enum Change {
    Language,
    Workspaces,
}

/// A language change can reorder rows but preserves their identities. A deleted
/// workspace's ID, on the other hand, can be reused by a new workspace.
pub(crate) fn refresh_edit(app: &FilmcraftApp, ctx: &egui::Context, change: Change) {
    super::dialogs::host(ctx).with(|host| {
        if let Some(dialog) = host.get_mut_by_id::<EditWorkspaces>(dialog_id(EDIT_KEY)) {
            if let Some(rows) = dialog.rows_id {
                cancel_rename::<usize>(ctx, rows);
            }
            let mut updated = EditWorkspaces::new(app);
            if matches!(change, Change::Language)
                && let Some(id) = &dialog.selected
            {
                updated.select(id);
            }
            *dialog = updated;
        }
    });
}

fn open_edit(app: &FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let dialog = EditWorkspaces::new(app);
    let _ = super::dialogs::host(ctx).with(|host| host.open_unless_open(dialog).ok());
    Ok(json!({"dialog": "editWorkspaces", "workspaces": dock::names(&app.workspaces)}))
}

/// The Window ▸ Workspaces rows of the framework menu bar: every workspace, the current one
/// checked. The layout commands (Reset, Save Changes, Save as New, Edit) are the command table's.
pub(crate) fn workspace_rows(app: &FilmcraftApp) -> Vec<craft::menu::Row> {
    let mut names = dock::names(&app.workspaces);
    names.sort_by_cached_key(|n| {
        let id = format!("window.workspace.{}", slug(n));
        let label = crate::menus::UI_COMMANDS.iter().find(|cmd| cmd.id == id).map_or(n.as_str(), |cmd| cmd.label);
        crate::i18n::I18N.t(crate::i18n::lang(), label).to_lowercase()
    });
    names
        .into_iter()
        .map(|n| {
            let on = n == app.ui.workspace;
            let command = format!("window.workspace.{}", slug(&n));
            let label = crate::menus::UI_COMMANDS.iter().find(|cmd| cmd.id == command).map_or(n.as_str(), |cmd| cmd.label);
            craft::menu::Row::new(&["Window", "Workspaces"], command.as_str(), crate::i18n::I18N.t(crate::i18n::lang(), label).to_string())
                .english(label)
                .kind(craft::menu::ItemKind::Check(on))
        })
        .collect()
}

/// Runs what New Workspace and Edit Workspaces answered. Called once a pass; the dialogs
/// themselves are drawn by the window's dialog host.
pub fn dialogs(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let host = super::dialogs::host(ctx);
    let edit_id = dialog_id(EDIT_KEY);
    let (named, taken, closed) = host.with(|h| {
        let named = h.take::<HostedNewWorkspace<PanelKind>>();
        let taken = h.get_mut_by_id::<EditWorkspaces>(edit_id).and_then(|dialog| dialog.choice.take());
        let closed = h.take_by_id::<EditWorkspaces>(edit_id).and_then(DialogResult::ok);
        (named, taken, closed)
    });
    if let Some(DialogResult::Ok(value)) = named {
        if replaces_unseen(app, ctx, &value.name) {
            // asked again over the workspaces as they are now, where the dialog says OK replaces it
            app.ui.status = format!("a workspace named `{}` was saved meanwhile; OK again replaces it", value.name.trim());
            open_new_with(app, ctx, value);
        } else if let Err(e) = save_new(app, ctx, &value.name, value.keeps, true) {
            // an error after OK goes to the status line: the answer is given and the dialog is closed
            app.ui.status = e;
        }
    }
    for choice in taken.into_iter().chain(closed) {
        let Some(id) = choice.entry else { continue };
        let done = match choice.action.as_str() {
            ListManagerChoice::RENAME => rename(app, ctx, &id, &choice.name),
            "delete" | "restoreOriginal" => remove(app, ctx, &id),
            _ => Err(crate::i18n::t("Unsupported workspace action").to_string()),
        };
        if let Err(e) = done {
            app.ui.status = e;
        }
    }
}
