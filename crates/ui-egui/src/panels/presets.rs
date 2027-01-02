//! Effect presets in the UI: the Presets bin of the Effects panel (built-in and user presets; drag
//! onto a clip or double-click to apply to the selection; right-click a user preset to delete or
//! export it) and the Save Preset dialog (Effect Controls ▸ right-click an effect ▸ Save Preset…).
//!
//! The bin holds one folder per effect that has presets (`Presets/<effect id>`), plus Multiple
//! Effects (`Presets/:multiple`) for presets of several different effects and No Effects
//! (`Presets/:none`); inside each, a preset's `Folder ▸ Name` path nests as before
//! (`Presets/<effect id>/<Folder ▸ Sub>`).
//!
//! Automation ids: `effects.preset.<name>`, `effects.presetFolder.<folder key>`, `savePreset.name`, `savePreset.description`,
//! `savePreset.keyframes.<scale|anchorIn|anchorOut|none>`, `savePreset.ok`, `savePreset.cancel`.

use std::collections::BTreeMap;

use craft::host::{PickRequest, Picked};
use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::open::{OpenRequest, request_open};
use serde_json::json;

use crate::FilmcraftApp;
use filmcraft_engine::presets::EffectPreset;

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

/// The effect group of the Presets bin a preset belongs to: the one effect it holds (however many
/// instances of it), several different effects, or none.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PresetGroup {
    Effect(String),
    Multiple,
    NoEffects,
}

impl PresetGroup {
    fn of(preset: &EffectPreset) -> Self {
        let mut ids = preset.effects.iter().map(|e| e.effect.as_str());
        match ids.next() {
            None => Self::NoEffects,
            Some(first) if ids.all(|id| id == first) => Self::Effect(first.to_owned()),
            Some(_) => Self::Multiple,
        }
    }

    /// The folder's stable key segment: the effect id, or a sentinel no effect id can take.
    fn key(&self) -> &str {
        match self {
            Self::Effect(id) => id,
            Self::Multiple => ":multiple",
            Self::NoEffects => ":none",
        }
    }

    /// The folder's label, whether it passes through the interface catalog, and whether it is a
    /// Legacy effect (so it reads like that effect's own row).
    fn label(&self) -> (String, bool, bool) {
        match self {
            Self::Effect(id) => match filmcraft_project::find_effect(id) {
                Some(d) => (d.name.to_owned(), true, d.category.first() == Some(&"Legacy")),
                // an effect this build does not know: its id verbatim, as `presets.list` reports it
                None => (id.clone(), false, false),
            },
            Self::Multiple => (tl!("Multiple Effects").to_owned(), false, false),
            Self::NoEffects => (tl!("No Effects").to_owned(), false, false),
        }
    }
}

/// A preset's name inside its folder: the last part of its `Folder ▸ Name` path.
fn leaf_name(name: &str) -> &str {
    name.rsplit(" ▸ ").next().map(str::trim).filter(|leaf| !leaf.is_empty()).unwrap_or(name)
}

/// Whether the Effects panel's search shows `p` for `filter`: its whole name; for a built-in, the
/// label its row shows; or the name of an effect it holds. Labels include the English beside them
/// when `show_english` is set.
pub(super) fn matches_preset(p: &EffectPreset, filter: &str, show_english: bool) -> bool {
    crate::i18n::matches_query(&p.name, filter)
        || p.builtin && crate::i18n::matches_query(&super::effects::effect_display_label(leaf_name(&p.name), true, false, show_english), filter)
        || p.effects
            .iter()
            .any(|e| e.def().map_or_else(|| crate::i18n::matches_query(&e.effect, filter), |d| super::effects::matches_effect(d, filter, show_english)))
}

/// The Presets bin: one folder per effect group, each holding its presets' `▸` folder tree. Groups
/// of one effect come first, sorted by their shown name; Multiple Effects and No Effects follow.
fn preset_groups(presets: &[EffectPreset], filter: &str, show_english: bool) -> Vec<(PresetGroup, PresetNode)> {
    let mut groups: Vec<(PresetGroup, PresetNode)> = Vec::new();
    for (i, p) in presets.iter().enumerate() {
        if !matches_preset(p, filter, show_english) {
            continue;
        }
        let group = PresetGroup::of(p);
        let at = match groups.iter().position(|(g, _)| *g == group) {
            Some(at) => at,
            None => {
                groups.push((group, PresetNode::default()));
                groups.len() - 1
            }
        };
        let parts: Vec<&str> = p.name.split(" ▸ ").map(str::trim).filter(|s| !s.is_empty()).collect();
        groups[at].1.insert(&parts, i);
    }
    groups.sort_by_cached_key(|(group, _)| {
        let (label, translate, _) = group.label();
        let shown = if translate { crate::i18n::t(&label).to_owned() } else { label };
        (!matches!(group, PresetGroup::Effect(_)), matches!(group, PresetGroup::NoEffects), shown.to_lowercase())
    });
    groups
}

fn has_builtin(node: &PresetNode, presets: &[EffectPreset]) -> bool {
    node.presets.iter().any(|&i| presets.get(i).is_some_and(|p| p.builtin)) || node.folders.values().any(|child| has_builtin(child, presets))
}

/// Visible rows below the Presets folder, in tree order.
pub(super) fn preset_rows(app: &FilmcraftApp, filter: &str) -> Vec<super::effects::Row> {
    use super::effects::{Row, RowKind};
    /// `group` is the effect group's key (`Presets/<effect id>`); `prefix` the `▸` path inside it.
    fn append(rows: &mut Vec<Row>, node: &PresetNode, presets: &[EffectPreset], app: &FilmcraftApp, filter: &str, (group, prefix): (&str, &str), depth: usize) {
        for (name, child) in &node.folders {
            let path = if prefix.is_empty() { name.clone() } else { format!("{prefix} ▸ {name}") };
            let key = format!("{group}/{path}");
            let open = super::effects::is_open(app, &key, filter);
            let mut row = Row::folder(key, name.clone(), depth, open, true);
            row.translate = has_builtin(child, presets);
            rows.push(row);
            if open {
                append(rows, child, presets, app, filter, (group, &path), depth + 1);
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
    let mut rows = Vec::new();
    if filter.is_empty() {
        rows.push(Row::leaf(RowKind::Action("presets.import".into()), tl!("Import Presets…").into(), 1));
        rows.push(Row::leaf(RowKind::Action("presets.scan".into()), tl!("Scan Presets Folder").into(), 1));
    }
    for (group, tree) in preset_groups(&presets, filter, app.session.prefs.general.show_english_labels) {
        let key = format!("Presets/{}", group.key());
        let open = super::effects::is_open(app, &key, filter);
        let (label, translate, legacy) = group.label();
        let mut row = Row::folder(key.clone(), label, 1, open, true);
        row.translate = translate;
        row.legacy = legacy;
        rows.push(row);
        if open {
            append(&mut rows, &tree, &presets, app, filter, (&key, ""), 2);
        }
    }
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
        "presets.delete" => {
            if let Err(e) = app.session.execute(cmd, json!({"name": name})) {
                app.ui.status = e.to_string();
            }
        }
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
