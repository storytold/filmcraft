//! Window ▸ Workspaces, like Premiere: the built-in and the user's own workspaces in one
//! alphabetical list, then Reset to Saved Layout, Save Changes to this Workspace, Save as New
//! Workspace… and Edit Workspaces… (rename, delete). Saved layouts live in `workspaces.json` beside the
//! preferences file. A built-in workspace can be changed and reset but not deleted or renamed;
//! deleting its saved changes brings back the original. The workspaces are the app's
//! `WorkspaceSet`; its two dialogs run on the window's dialog host.

use craft::behavior::dock::{WorkspaceChrome, WorkspaceError, WorkspaceKeeps};
use craft::ui::dialog::{DialogResult, dialog_id};
use craft::ui::patterns::dock::{EditWorkspacesAction, HostedEditWorkspaces, HostedNewWorkspace, NewWorkspace, WorkspaceRemoval};
use craft::ui::patterns::form_dialogs::ListManagerLayout;
use serde::Deserialize as _;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::{self, PanelKind, SavedWorkspace, is_builtin, slug};

/// Command ids under `window.workspace.` that are not workspace names.
const ACTIONS: [&str; 7] = ["reset", "saveChanges", "saveAs", "edit", "importFromProjects", "rename", "delete"];

/// The key of the Edit Workspaces dialog on the host.
const EDIT_KEY: &str = "workspace.edit";

/// `window.workspace.*`: switch (`window.workspace.<name>`), `reset`, `saveChanges`,
/// `saveAs {name?}` (no name: open the dialog), `edit`, `importFromProjects {on?}` (no `on`: toggle),
/// `rename {from, to}`, `delete {name}`.
// `ctx` is needed to open a dialog.
pub fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    let ws = id.strip_prefix("window.workspace.")?;
    let arg = |k: &str| params.get(k).and_then(Value::as_str).map(str::to_string);
    let r = match ws {
        "reset" => {
            let n = app.ui.workspace.clone();
            app.forget_remembered_layout(&n).map(|()| json!({"workspace": n}))
        }
        "saveChanges" => save_changes(app),
        "saveAs" => match arg("name") {
            Some(n) => save_new(app, &n, WorkspaceKeeps::NONE, false),
            None => open_new(app, ctx),
        },
        "edit" => open_edit(app, ctx),
        "importFromProjects" => {
            let before = app.import_workspaces;
            app.import_workspaces = params.get("on").and_then(Value::as_bool).unwrap_or(!before);
            let saved = app.set_workspaces();
            if saved.is_err() {
                app.import_workspaces = before;
            }
            saved.map(|()| json!({"importFromProjects": app.import_workspaces}))
        }
        "rename" => match dock::workspace_id(&app.workspaces, &arg("from").unwrap_or_default()) {
            Some(id) => rename(app, &id, &arg("to").unwrap_or_default()),
            None => Err(format!("unknown workspace `{}`", arg("from").unwrap_or_default())),
        },
        "delete" => match dock::workspace_id(&app.workspaces, &arg("name").unwrap_or_default()) {
            Some(id) => remove(app, &id),
            None => Err(format!("unknown workspace `{}`", arg("name").unwrap_or_default())),
        },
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
fn save_changes(app: &mut FilmcraftApp) -> Result<Value, String> {
    app.sync_live();
    app.workspaces.save_changes(&app.dock_live).map_err(|e| refusal(&e))?;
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
fn save_new(app: &mut FilmcraftApp, name: &str, keeps: WorkspaceKeeps, replace: bool) -> Result<Value, String> {
    let name = new_name(app, name, replace)?;
    app.sync_live();
    let live = (*app.dock_live).clone();
    app.workspaces.save(&name, live, WorkspaceChrome::default(), keeps).map_err(|e| refusal(&e))?;
    app.ui.workspace = name.clone();
    app.set_workspaces()?;
    Ok(json!({"saved": name, "workspace": name}))
}

/// Rename the saved workspace `id`.
fn rename(app: &mut FilmcraftApp, id: &str, to: &str) -> Result<Value, String> {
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
    Ok(json!({"renamed": from, "to": to}))
}

/// Delete a user workspace; on a built-in, drop its saved changes (back to the original).
fn remove(app: &mut FilmcraftApp, id: &str) -> Result<Value, String> {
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
    app.set_workspaces()?;
    Ok(if builtin { json!({"restored": name}) } else { json!({"deleted": name}) })
}

/// The layout a project file was saved with, read and checked like a saved workspace: its workspace's name and the
/// layout. `None` when this app can't show it.
fn read_project_layout(raw: &Value) -> Option<(String, dock::Layout)> {
    let saved = SavedWorkspace::deserialize(raw).ok()?;
    let layout = dock::read_saved(&saved)?.layout().clone();
    Some((saved.name, layout))
}

/// Once a pass (#2258): a project that was just opened shows the layout it was saved with, when Import Workspace from
/// Projects is on. Waits for the workspace in use to come back at launch, which would replace that layout.
pub(crate) fn import_project_layout(app: &mut FilmcraftApp) {
    if !app.layout_in_use() {
        return;
    }
    let Some(raw) = app.session.state.opened_workspace_layout.take() else { return };
    if !app.import_workspaces {
        return;
    }
    match read_project_layout(&raw) {
        Some((name, layout)) => app.show_project_layout(&name, layout),
        None => app.ui.status = tl!("The project's saved workspace can't be shown; the current layout stays.").into(),
    }
}

/// Runs the save command `id` with the layout in use as the one the file stores (#2258). Every save the window starts
/// goes through here, so it stores a layout changed since the last pass too (#2456 review). A project whose own layout
/// is still to be shown (opened since the last pass) keeps that one, as does a save before the window's first pass.
pub(crate) fn save_project(app: &mut FilmcraftApp, id: &str, params: Value) -> Result<Value, filmcraft_engine::EngineError> {
    let opened = app.session.state.opened_workspace_layout.as_ref();
    let to_show = app.import_workspaces && opened.is_some_and(|raw| read_project_layout(raw).is_some());
    if app.layout_in_use()
        && !to_show
        && let Ok(live) = SavedWorkspace::new(&app.ui.workspace, &dock::without_bins(&app.ui.dock))
    {
        app.session.state.workspace_layout = serde_json::to_value(live).ok();
    }
    app.session.execute(id, params)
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

/// Open Edit Workspaces on the window's dialog host.
fn open_edit(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let dialog = HostedEditWorkspaces::new(&app.workspaces)
        .automation_key("workspaces.edit")
        // Production listed the workspaces first, then the name with Rename, with Delete and Close in the foot.
        .layout(ListManagerLayout::Stacked)
        // Its one Delete button read Restore Original on a changed built-in workspace.
        .removal(WorkspaceRemoval::Switching);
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
        let taken = h.get_dyn_mut(edit_id).and_then(|d| d.downcast_mut::<HostedEditWorkspaces<PanelKind>>()).and_then(|d| d.take_action());
        let closed = h.take::<HostedEditWorkspaces<PanelKind>>().and_then(DialogResult::ok);
        (named, taken, closed)
    });
    if let Some(DialogResult::Ok(value)) = named {
        if replaces_unseen(app, ctx, &value.name) {
            // asked again over the workspaces as they are now, where the dialog says OK replaces it
            app.ui.status = format!("a workspace named `{}` was saved meanwhile; OK again replaces it", value.name.trim());
            open_new_with(app, ctx, value);
        } else if let Err(e) = save_new(app, &value.name, value.keeps, true) {
            // an error after OK goes to the status line: the answer is given and the dialog is closed
            app.ui.status = e;
        }
    }
    let actions: Vec<EditWorkspacesAction> = taken.into_iter().chain(closed).collect();
    if actions.is_empty() {
        return;
    }
    for action in actions {
        let done = match action {
            EditWorkspacesAction::Rename { id, name, .. } => rename(app, &id, &name),
            EditWorkspacesAction::Delete(id) | EditWorkspacesAction::RestoreOriginal(id) => remove(app, &id),
            _ => Err(crate::i18n::t("Unsupported workspace action").to_string()),
        };
        if let Err(e) = done {
            app.ui.status = e;
        }
    }
    host.with(|h| {
        if let Some(dialog) = h.get_dyn_mut(edit_id).and_then(|d| d.downcast_mut::<HostedEditWorkspaces<PanelKind>>()) {
            dialog.refresh(&app.workspaces);
        }
    });
}
