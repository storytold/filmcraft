//! Window ▸ Workspaces, like Premiere: the built-in and the user's own workspaces in one
//! alphabetical list, then Reset to Saved Layout, Save Changes to this Workspace, Save as New
//! Workspace… and Edit Workspaces… (rename, delete). Saved layouts live in `workspaces.json` beside the
//! preferences file. A built-in workspace can be changed and reset but not deleted or renamed;
//! deleting its saved changes brings back the original. The workspaces are the app's
//! `WorkspaceSet`; its two dialogs run on the window's dialog host.

use craft::behavior::dock::{WorkspaceChrome, WorkspaceError, WorkspaceKeeps};
use craft::ui::dialog::{DialogResult, dialog_id};
use craft::ui::patterns::dock::{EditWorkspacesAction, HostedEditWorkspaces, HostedNewWorkspace, NewWorkspace};
use craft::ui::patterns::form_dialogs::ListManagerLayout;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::{self, PanelKind, is_builtin, slug};

/// Command ids under `window.workspace.` that are not workspace names.
const ACTIONS: [&str; 6] = ["reset", "saveChanges", "saveAs", "edit", "rename", "delete"];

/// The key of the Edit Workspaces dialog on the host.
const EDIT_KEY: &str = "workspace.edit";

/// `window.workspace.*`: switch (`window.workspace.<name>`), `reset`, `saveChanges`,
/// `saveAs {name?}` (no name: open the dialog), `edit`, `rename {from, to}`, `delete {name}`.
// PLAN: the caller in `menus.rs` (shell-w9) passes its `ctx`, which opening a dialog needs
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

/// A trimmed new workspace name, or why it can't be used. `replace` lets a saved workspace's name
/// through (New Workspace's OK replaces it); a built-in's never passes.
fn new_name(app: &FilmcraftApp, name: &str, replace: bool) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("the workspace needs a name".into());
    }
    if ACTIONS.iter().any(|a| a.eq_ignore_ascii_case(&slug(name))) {
        return Err(format!("`{name}` can't be used as a workspace name"));
    }
    if let Some(n) = dock::find(&app.workspaces, name)
        && !(replace && !is_builtin(&n))
    {
        return Err(format!("a workspace named `{n}` already exists"));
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
    app.workspaces.rename(id, &to).map_err(|e| refusal(&e))?;
    if app.ui.workspace == from {
        app.ui.workspace = to.clone();
    }
    app.set_workspaces()?;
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
        app.workspaces.delete(id, live).map_err(|e| refusal(&e))?;
    }
    if was_current {
        app.show_current_workspace();
    }
    app.set_workspaces()?;
    Ok(if builtin { json!({"restored": name}) } else { json!({"deleted": name}) })
}

/// Open New Workspace on the window's dialog host.
fn open_new(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let mut value = NewWorkspace::default();
    value.name = tl!("Untitled Workspace").into();
    let dialog = HostedNewWorkspace::new(&app.workspaces).offered(WorkspaceKeeps::NONE).value(value).automation_key("workspaces.save");
    let _ = super::dialogs::host(ctx).with(|host| host.open_unless_open(dialog).ok());
    Ok(json!({"dialog": "saveWorkspace"}))
}

/// Open Edit Workspaces on the window's dialog host.
fn open_edit(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let dialog = HostedEditWorkspaces::new(&app.workspaces)
        .automation_key("workspaces.edit")
        // Production listed the workspaces first, then the name with Rename, with Delete and Close in the foot.
        .layout(ListManagerLayout::Stacked);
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
            // PLAN: assumed `crate::i18n::{I18N, lang}` (shell-w16)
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
        // an error after OK goes to the status line: the answer is given and the dialog is closed
        if let Err(e) = save_new(app, &value.name, value.keeps, true) {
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
    // PLAN: assumed `HostedEditWorkspaces::refresh(&WorkspaceSet<P>)` (shell-w3, sh.C9)
    host.with(|h| {
        if let Some(dialog) = h.get_dyn_mut(edit_id).and_then(|d| d.downcast_mut::<HostedEditWorkspaces<PanelKind>>()) {
            dialog.refresh(&app.workspaces);
        }
    });
}
