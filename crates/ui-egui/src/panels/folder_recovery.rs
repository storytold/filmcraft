//! Project-panel forms for retained saves of a local project folder.
use super::command_forms::{self, Accepted, ActionDone, FormOwner};
use crate::FilmcraftApp;
use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};

enum Step {
    Versions { before: Option<u64> },
    Sequences(String),
    Limits(Value),
    Cleanup(Option<String>),
}
struct Owner {
    project: Arc<()>,
    step: Step,
    preview: Option<JoinHandle<Result<Value, String>>>,
    show_confirm: Arc<AtomicBool>,
}

fn execute(app: &mut FilmcraftApp, id: &str, p: Value) -> Result<Value, String> {
    app.session.execute(id, p).map_err(|e| e.to_string())
}

pub(super) fn open(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str) -> Result<Value, String> {
    let step = match id {
        "project.recoveryVersions" => Step::Versions { before: None },
        "project.recoveryRetention" => Step::Limits(execute(app, id, json!({}))?),
        _ => Step::Cleanup(None),
    };
    show(app, ctx, step)
}

fn show(app: &mut FilmcraftApp, ctx: &egui::Context, mut step: Step) -> Result<Value, String> {
    let mut fields = DialogFields::new();
    let mut rows = Vec::new();
    let note: String;
    let mut preview = None;
    let show_confirm = Arc::new(AtomicBool::new(false));
    let (key, title, ok) = match &mut step {
        Step::Versions { before } => {
            let page = execute(app, "project.recoveryVersions", before.map_or(json!({}), |n| json!({"before":n})))?;
            let mut options = Vec::new();
            let mut earlier = None;
            for v in page["versions"].as_array().into_iter().flatten() {
                let n = &v["number"];
                if let Some(hash) = v["revision"].as_str() {
                    if !options.is_empty() && earlier.is_none() {
                        earlier = Some(hash.to_owned());
                    }
                    options.push((hash.to_owned(), tlf!("Save {n}", n).into()));
                }
                for m in v["moves"].as_array().into_iter().flatten() {
                    let seq = &m["sequence"];
                    options.push((m["snapshot"].as_str().unwrap_or_default().to_owned(), tlf!("Save {n} · moved sequence {seq}", n, seq).into()));
                }
            }
            if let Some(cursor) = page["before"].as_u64() {
                options.push((format!("older-{cursor}"), tl!("Older saves…").into()));
            }
            if let Some((first, _)) = options.first() {
                fields.set("save", if before.is_none() { earlier.unwrap_or_else(|| first.clone()) } else { first.clone() });
            }
            rows.push(Param::new("save", tl!("Saved version"), ParamKind::choice(options, None)).not_remembered());
            note = tl!("Newest first. Select a save to browse its sequences.").into();
            ("sequenceRecovery", tl!("Sequence Recovery"), tl!("Browse"))
        }
        Step::Sequences(hash) => {
            let result = execute(app, "project.recoverySequences", json!({"revision":hash}))?;
            let sequences: Vec<(u64, String)> = serde_json::from_value(result["sequences"].clone()).map_err(|e| e.to_string())?;
            let Some((first, _)) = sequences.first() else { return Err(tl!("This save contains no sequences.").into()) };
            fields.set("sequence", first.to_string());
            let options = sequences.into_iter().map(|(id, name)| (id.to_string(), format!("{name} (#{id})").into())).collect();
            rows.push(Param::new("sequence", tl!("Sequence"), ParamKind::choice(options, None)).not_remembered());
            note = tl!("Adds a recovered copy. Save the project to keep it.").into();
            ("restoreCopy", tl!("Recover Sequence"), tl!("Restore Copy"))
        }
        Step::Limits(policy) => {
            fields.set("enabled", policy["enabled"] == true);
            rows.push(Param::new("enabled", tl!("Allow backup cleanup"), ParamKind::bool(false)).not_remembered());
            for (name, label) in [("max_bin_backups", tl!("Backups across all bins")), ("versions_per_bin", tl!("Versions per bin"))] {
                fields.set(name, policy[name].as_i64().unwrap_or(1));
                rows.push(Param::new(name, label, ParamKind::int(Some(1), Some(u32::MAX.into()), 1)).not_remembered());
            }
            note = tl!("Applying limits keeps all backups. Use Preview Backup Cleanup to remove old saves.").into();
            ("binLimits", tl!("Bin Backup Limits"), tl!("Apply"))
        }
        Step::Cleanup(_) => {
            let task = app.session.backup_preview_task().map_err(|e| e.to_string())?;
            let repaint = ctx.clone();
            preview = Some(
                std::thread::Builder::new()
                    .name("filmcraft-backup-preview".into())
                    .spawn(move || {
                        let result = task().map_err(|e| e.to_string());
                        repaint.request_repaint();
                        result
                    })
                    .map_err(|e| e.to_string())?,
            );
            note = tl!("Checking saved versions…").into();
            rows.push(Param::new("confirm", tl!("I understand this cannot be undone"), ParamKind::bool(false)).not_remembered());
            ("backupCleanup", tl!("Preview Backup Cleanup"), tl!("Clean Up"))
        }
    };
    let ready = show_confirm.clone();
    let mut form = HostedParamDialog::command(ctx, key, fields, move |fields| {
        let visible = key != "backupCleanup" || ready.load(Ordering::Acquire);
        let enabled = key != "backupCleanup" || (visible && fields.bool("confirm") == Some(true));
        ParamDialog::command(key, title, if visible { rows.clone() } else { Vec::new() })
            .ok_label(ok.into())
            .ok_enabled(enabled)
            .values(Bind::bound(fields))
            .shaped(command_forms::width(command_forms::MENU_DIALOG))
    });
    form.set_notes(vec![note.into()]);
    let owner = Owner { preview, show_confirm, project: app.session.project_instance.clone(), step };
    command_forms::open(app, ctx, form, Box::new(owner))
}

impl FormOwner for Owner {
    fn each_pass(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, form: &mut HostedParamDialog) -> ActionDone {
        if !Arc::ptr_eq(&self.project, &app.session.project_instance) {
            return ActionDone::Close;
        }
        if let Some(handle) = self.preview.as_ref() {
            if !handle.is_finished() {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                return ActionDone::Stay;
            }
            if let Some(handle) = self.preview.take() {
                let message = match handle.join() {
                    Ok(Ok(preview)) => {
                        if let Some(token) = preview["confirmation"].as_str() {
                            self.step = Step::Cleanup(Some(token.to_owned()));
                            self.show_confirm.store(true, Ordering::Release);
                            tlf!(
                                "Older saves to retire: {versions}. Unused records to delete: {records}.",
                                versions = preview["versions"],
                                records = preview["records"]
                            )
                        } else {
                            tl!("No cleanup is due. Check Bin Backup Limits to change the policy.").into()
                        }
                    }
                    Ok(Err(e)) => e,
                    Err(_) => tl!("Could not preview backup cleanup.").into(),
                };
                form.set_notes(vec![message.into()]);
            }
        }
        ActionDone::Stay
    }

    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        if !Arc::ptr_eq(&self.project, &app.session.project_instance) {
            return Accepted::Refused(tl!("The project changed. Reopen this dialog.").into());
        }
        let f = &result.fields;
        let answer = match &self.step {
            Step::Versions { .. } => {
                let value = f.text("save").unwrap_or_default();
                if let Some(before) = value.strip_prefix("older-").and_then(|v| v.parse().ok()) {
                    show(app, ctx, Step::Versions { before: Some(before) })
                } else {
                    show(app, ctx, Step::Sequences(value.to_owned()))
                }
            }
            Step::Sequences(hash) => {
                execute(app, "project.restoreSequenceCopy", json!({"revision":hash,"sequence":f.text("sequence").and_then(|v|v.parse::<u64>().ok())}))
            }
            Step::Limits(old) => execute(
                app,
                "project.configureRetention",
                json!({"previous":old,"policy":{
                    "enabled":f.bool("enabled"),"max_bin_backups":f.int("max_bin_backups"),"versions_per_bin":f.int("versions_per_bin")
                }}),
            ),
            Step::Cleanup(Some(token)) if f.bool("confirm") == Some(true) => execute(app, "project.cleanUpBackups", json!({"confirmation":token})),
            _ => return Accepted::Refused(tl!("Confirm cleanup first.").into()),
        };
        match answer {
            Ok(value) => {
                if value.get("job").is_some() {
                    app.ui.status = tl!("Cleaning up backups in Background Tasks").into();
                }
                if value.get("item").is_some() {
                    app.ui.status = tl!("Sequence recovered. Save to keep the copy.").into();
                }
                Accepted::Close
            }
            Err(e) => Accepted::Refused(e),
        }
    }
}
