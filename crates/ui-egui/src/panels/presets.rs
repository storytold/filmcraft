//! Effect presets in the UI: the Presets bin of the Effects panel (built-in and user presets; drag
//! onto a clip or double-click to apply to the selection; right-click a user preset to delete or
//! export it) and the Save Preset dialog (Effect Controls ▸ right-click an effect ▸ Save Preset…).
//!
//! Automation ids: `effects.preset.<name>`, `savePreset.name`, `savePreset.description`,
//! `savePreset.keyframes.<scale|anchorIn|anchorOut|none>`, `savePreset.ok`, `savePreset.cancel`, and the Delete Preset
//! question's `effects.deletePreset.ok` (Delete) and `effects.deletePreset.cancel`.

use std::collections::BTreeMap;

use craft::host::{PickRequest, Picked};
use craft::ui::contract::Bind;
use craft::ui::dialog::{DialogResult, PromptChoice, StandardPrompt};
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::open::{OpenRequest, request_open};
use serde_json::json;

use crate::FilmcraftApp;
use filmcraft_engine::presets::EffectPreset;

/// The Delete Preset question's automation key and instance.
const DELETE_PROMPT: &str = "effects.deletePreset";

/// One node of the Presets bin: sub-folders and preset indices, built from the `" ▸ "` separator
/// in preset names (Premiere bin paths arrive that way from `.prfpset` files).
#[derive(Default)]
struct PresetNode {
    folders: BTreeMap<String, PresetNode>,
    presets: Vec<usize>,
}

impl PresetNode {
    fn insert(&mut self, path: &[&str], index: usize) {
        match path.split_first() {
            Some((folder, rest)) if !rest.is_empty() => self.folders.entry((*folder).to_string()).or_default().insert(rest, index),
            Some((leaf, _)) if !leaf.is_empty() => self.presets.push(index),
            _ => self.presets.push(index),
        }
    }
}

/// A preset's name inside its folder: the last part of its `Folder ▸ Name` path.
fn leaf_name(name: &str) -> &str {
    name.rsplit(" ▸ ").next().map(str::trim).filter(|leaf| !leaf.is_empty()).unwrap_or(name)
}

/// Whether the Effects panel's search shows `p` for `filter`: its whole name or, for a built-in, the
/// label its row shows (with the English beside it when `show_english` is set).
pub(super) fn matches_preset(p: &EffectPreset, filter: &str, show_english: bool) -> bool {
    crate::i18n::matches_query(&p.name, filter)
        || p.builtin && crate::i18n::matches_query(&super::effects::effect_display_label(leaf_name(&p.name), true, false, show_english), filter)
}

fn preset_tree(presets: &[EffectPreset], filter: &str, show_english: bool) -> PresetNode {
    let mut root = PresetNode::default();
    for (i, p) in presets.iter().enumerate() {
        if !matches_preset(p, filter, show_english) {
            continue;
        }
        let parts: Vec<&str> = p.name.split(" ▸ ").map(str::trim).filter(|s| !s.is_empty()).collect();
        root.insert(&parts, i);
    }
    root
}

fn has_builtin(node: &PresetNode, presets: &[EffectPreset]) -> bool {
    node.presets.iter().any(|&i| presets.get(i).is_some_and(|p| p.builtin)) || node.folders.values().any(|child| has_builtin(child, presets))
}

/// Visible rows below the Presets folder, in tree order.
pub(super) fn preset_rows(app: &FilmcraftApp, filter: &str) -> Vec<super::effects::Row> {
    use super::effects::{Row, RowKind};
    fn append(rows: &mut Vec<Row>, node: &PresetNode, presets: &[EffectPreset], app: &FilmcraftApp, filter: &str, prefix: &str, depth: usize) {
        for (name, child) in &node.folders {
            let path = if prefix.is_empty() { name.clone() } else { format!("{prefix} ▸ {name}") };
            let key = format!("Presets/{path}");
            let open = super::effects::is_open(app, &key, filter);
            let mut row = Row::folder(key, name.clone(), depth, open, true);
            row.translate = has_builtin(child, presets);
            rows.push(row);
            if open {
                append(rows, child, presets, app, filter, &path, depth + 1);
            }
        }
        for &index in &node.presets {
            if let Some(preset) = presets.get(index) {
                // inside its folder a preset shows the last part of its `Folder ▸ Name` path; the tooltip keeps it whole
                let shown = leaf_name(&preset.name);
                let mut row = Row::leaf(RowKind::Preset(preset.name.clone()), shown.to_owned(), depth);
                row.tip = Some(if preset.description.is_empty() { preset.name.clone() } else { preset.description.clone() });
                row.accent = !preset.builtin;
                row.translate = preset.builtin;
                rows.push(row);
            }
        }
    }
    let presets = app.session.presets.all();
    let tree = preset_tree(&presets, filter, app.session.prefs.general.show_english_labels);
    let mut rows = Vec::new();
    if filter.is_empty() {
        rows.push(Row::leaf(RowKind::Action("presets.import".into()), tl!("Import Presets…").into(), 1));
        rows.push(Row::leaf(RowKind::Action("presets.scan".into()), tl!("Scan Presets Folder").into(), 1));
    }
    append(&mut rows, &tree, &presets, app, filter, "", 1);
    rows
}

/// Run a Presets-bin action.
pub fn run(app: &mut FilmcraftApp, ctx: &egui::Context, cmd: &str, name: &str) {
    match cmd {
        "presets.apply" => {
            if let Err(e) = app.session.execute(cmd, json!({"preset": name})) {
                app.ui.status = e.to_string();
            }
        }
        "presets.delete" => ask_delete(app, ctx, name),
        "presets.revealFolder" => match app.session.presets.library_dir() {
            Some(dir) => {
                request_open(ctx, OpenRequest::File(dir));
            }
            None => app.ui.status = tl!("No presets folder: the app has no data directory").to_string(),
        },
        "presets.export" => {
            let name = name.to_string();
            let request = PickRequest::save("effectPresets").filter(tl!("Effect presets"), &["json"]).file_name(format!("{name}.json"));
            app.pick_ui(request, move |app, picked| {
                let Picked::Saved { path, .. } = picked else { return };
                if let Err(e) = app.session.execute("presets.export", json!({"path": path.to_string_lossy(), "names": [name]})) {
                    app.ui.status = e.to_string();
                }
            });
        }
        "presets.import" => {
            let request = PickRequest::open_many("effectPresets").filter(tl!("Effect presets"), &["prfpset", "json"]);
            app.pick_ui(request, |app, picked| {
                let Picked::Paths(paths) = picked else { return };
                let mut imported = 0usize;
                let mut skipped = 0usize;
                let mut warnings = 0usize;
                let mut errors = Vec::new();
                for path in paths {
                    match app.session.execute("presets.import", json!({"path": path.to_string_lossy()})) {
                        Ok(v) => {
                            imported += v["imported"].as_array().map_or(0, Vec::len);
                            skipped += v["skipped"].as_array().map_or(0, Vec::len);
                            warnings += v["warning_count"].as_u64().unwrap_or(0) as usize;
                        }
                        Err(e) => errors.push(e.to_string()),
                    }
                }
                if imported > 0 && !app.ui.expanded_fx.contains(&"Presets".to_string()) {
                    app.ui.expanded_fx.push("Presets".to_string());
                }
                app.ui.status = if let Some(e) = errors.first() {
                    if imported > 0 { tlf!("Imported {n} preset(s); not imported: {error}", n = imported, error = e) } else { e.clone() }
                } else if skipped > 0 && warnings > 0 {
                    tlf!(
                        "Imported {n} preset(s); {skipped} skipped, {warnings} with unsupported parameters",
                        n = imported,
                        skipped = skipped,
                        warnings = warnings
                    )
                } else if skipped > 0 {
                    tlf!("Imported {n} preset(s); {skipped} skipped", n = imported, skipped = skipped)
                } else if warnings > 0 {
                    tlf!("Imported {n} preset(s); {warnings} with unsupported parameters", n = imported, warnings = warnings)
                } else {
                    tlf!("Imported {n} preset(s)", n = imported)
                };
            });
        }
        "presets.scan" => match app.session.execute("presets.scan", json!({})) {
            Ok(v) => {
                let imported = v["imported"].as_u64().unwrap_or(0);
                let removed = v["removed"].as_u64().unwrap_or(0);
                let changed = v["changed"].as_bool().unwrap_or(false);
                app.ui.status = if let Some(e) = v["errors"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()) {
                    e.to_string()
                } else if imported > 0 || removed > 0 {
                    tlf!("Preset library updated: {imported} loaded, {removed} removed", imported = imported, removed = removed)
                } else if changed {
                    tl!("Preset library updated").to_string()
                } else {
                    tl!("Preset library is up to date").to_string()
                };
            }
            Err(e) => app.ui.status = e.to_string(),
        },
        _ => {}
    }
}

/// Asks before deleting the user preset `name`. The preset library lives outside the project, so the project's Undo
/// cannot bring a deleted preset back. Cancel is the default answer (Enter), as Escape is.
fn ask_delete(app: &mut FilmcraftApp, ctx: &egui::Context, name: &str) {
    let prompt = StandardPrompt::confirm_delete([name], 1)
        .title(tl!("Delete Preset"))
        .message(tlf!("Delete preset “{name}”? This cannot be undone.", name))
        .default_choice(PromptChoice::Cancel)
        .automation_key(DELETE_PROMPT)
        .tag(name.to_owned())
        .instance(DELETE_PROMPT);
    let host = super::dialogs::host(ctx);
    if let Some(old) = app.preset_delete_prompt.take() {
        host.with(|h| {
            h.cancel_by_id(ctx, old);
            h.take_by_id::<StandardPrompt>(old);
        });
    }
    app.preset_delete_prompt = Some(host.with(|h| h.open(prompt)));
}

/// Applies the answer to the Delete Preset question: Delete removes the preset and says so on the status line;
/// Cancel, Escape or a closed question keeps it.
pub(crate) fn delete_dialogs(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(id) = app.preset_delete_prompt else { return };
    let Some(result) = super::dialogs::host(ctx).with(|h| h.take_by_id::<StandardPrompt>(id)) else { return };
    app.preset_delete_prompt = None;
    let DialogResult::Ok(mut answer) = result else { return };
    if answer.choice != PromptChoice::Proceed {
        return;
    }
    let Some(name) = answer.take_tag::<String>() else { return };
    app.ui.status = match app.session.execute("presets.delete", json!({"name": name.as_str()})) {
        Ok(_) => tlf!("Deleted preset “{name}”", name),
        Err(e) => e.to_string(),
    };
}

/// Open the Save Preset dialog for effects of a clip.
pub fn open_save(app: &mut FilmcraftApp, ctx: &egui::Context, clip: u64, effects: Vec<usize>, name: &str) {
    let fields = DialogFields::from_pairs([("name", name), ("keyframes", "scale"), ("description", "")]);
    let form = HostedParamDialog::command(ctx, "savePreset", fields, |fields| {
        let enabled = fields.text("name").is_some_and(|name| !name.trim().is_empty());
        let params = vec![
            Param::new("name", tl!("Name"), ParamKind::text("")),
            Param::new(
                "keyframes",
                tl!("Type"),
                ParamKind::radio(
                    vec![
                        ("scale".into(), tl!("Scale").into()),
                        ("anchorIn".into(), tl!("Anchor to In Point").into()),
                        ("anchorOut".into(), tl!("Anchor to Out Point").into()),
                        ("none".into(), tl!("Without keyframes").into()),
                    ],
                    Some("scale".into()),
                ),
            ),
            Param::new("description", tl!("Description"), ParamKind::text("")).multiline(4),
        ];
        ParamDialog::command("savePreset", tl!("Save Preset"), params).ok_enabled(enabled).values(Bind::bound(fields))
    });
    if let Err(error) = super::command_forms::open(app, ctx, form, Box::new(SaveOwner { clip, effects })) {
        app.ui.status = error;
    }
}

struct SaveOwner {
    clip: u64,
    effects: Vec<usize>,
}

impl super::command_forms::FormOwner for SaveOwner {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> super::command_forms::Accepted {
        let fields = &result.fields;
        let name = fields.text("name").unwrap_or_default().trim();
        match app.session.execute(
            "presets.save",
            json!({
                "clip": self.clip,
                "effects": self.effects,
                "name": name,
                "description": fields.text("description").unwrap_or_default(),
                "keyframes": fields.text("keyframes").unwrap_or("scale"),
            }),
        ) {
            Ok(_) => {
                app.ui.status = tlf!("Saved preset “{name}”", name = name);
                super::command_forms::Accepted::Close
            }
            Err(error) => super::command_forms::Accepted::Refused(error.to_string()),
        }
    }
}
