//! Keyboard search over the effects and presets that can be applied to a clip selection.
use std::cell::RefCell;
use std::sync::Arc;

use craft::ui::contract::{Bind, Politeness, announce};
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use filmcraft_project::{EffectDef, EffectKind};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::panels::command_forms::{self, Accepted, FormOwner};

struct Entry {
    label: String,
    source: &'static str,
    effects: Vec<&'static EffectDef>,
    command: &'static str,
    args: Value,
}

// Keep the full preset path and the command arguments separate from the translated display name.
// Only collect this index once per opening, even for libraries with large keyframed presets.
fn catalog(app: &FilmcraftApp) -> Vec<Entry> {
    let mut entries = Vec::new();
    for d in filmcraft_project::effect_defs() {
        if d.intrinsic || filmcraft_project::graphic::is_layer_id(d.id) || !matches!(d.kind, EffectKind::Video | EffectKind::Audio) {
            continue;
        }
        entries.push(Entry {
            label: super::effect_display_label(d.name, true, d.category.first() == Some(&"Legacy")).into_owned(),
            source: "effects",
            effects: vec![d],
            command: "effects.apply",
            args: json!({"effect":d.id}),
        });
    }
    for p in app.session.presets.all() {
        entries.push(Entry {
            label: super::effect_display_label(&p.name, p.builtin, false).into_owned(),
            source: if p.builtin { "builtIn" } else { "saved" },
            effects: p.effects.iter().filter_map(|fx| fx.def()).collect(),
            command: "presets.apply",
            args: json!({"preset":p.name}),
        });
    }
    for p in filmcraft_render::lumetri_presets::presets() {
        entries.push(Entry {
            label: crate::i18n::t(p.name).into(),
            source: "builtIn",
            effects: filmcraft_project::find_effect("lumetri").into_iter().collect(),
            command: "lumetri.applyPreset",
            args: json!({"name":p.name}),
        });
    }
    entries
}

fn matches(entries: &[Entry], fields: &DialogFields) -> Vec<(String, String)> {
    let query = fields.text("query").unwrap_or_default().trim();
    let preset = fields.text("preset").unwrap_or_default().trim();
    let source = fields.text("source").unwrap_or("all");
    let mut found = Vec::new();
    if query.is_empty() && preset.is_empty() {
        return found;
    }
    for (i, entry) in entries.iter().enumerate() {
        if source != "all" && source != entry.source {
            continue;
        }
        if !preset.is_empty() && (entry.source == "effects" || !crate::i18n::matches_query(&entry.label, preset)) {
            continue;
        }
        let by_name = query.is_empty() || crate::i18n::matches_query(&entry.label, query);
        if by_name || entry.effects.iter().any(|d| super::matches_effect(d, query)) {
            let kind = match entry.source {
                "effects" => tl!("Effect"),
                "saved" => tl!("Saved Preset"),
                _ => tl!("Built-in Preset"),
            };
            let pair = (i.to_string(), format!("{} ({kind})", entry.label));
            if entry.label.eq_ignore_ascii_case(query) {
                found.insert(0, pair);
            } else {
                found.push(pair);
            }
        }
    }
    found
}

pub(in crate::panels) fn open(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let entries = Arc::new(catalog(app));
    let owner = Owner(entries.clone());
    let fields = DialogFields::from_pairs([("query", ""), ("source", "all"), ("preset", ""), ("result", "")]);
    // A redraw or an arrow key in Match needn't search every effect in every preset again.
    let cache = RefCell::new((["", "all", ""].map(String::from), Vec::new()));
    let context = ctx.clone();
    let form = HostedParamDialog::command(ctx, "quickApply", fields, move |fields| {
        let filters = ["query", "source", "preset"].map(|key| fields.text(key).unwrap_or_default().to_owned());
        let mut cache = cache.borrow_mut();
        if filters != cache.0 {
            *cache = (filters, matches(&entries, fields));
            if let Some((id, label)) = cache.1.first() {
                fields.set("result", id.clone());
                announce(&context, label.clone(), Politeness::Polite);
            } else {
                fields.set("result", String::new());
                announce(&context, tl!("No matches"), Politeness::Polite);
            }
        }
        let enabled = !cache.1.is_empty();
        let choice = if enabled {
            let options = cache.1.iter().map(|(key, name)| (key.clone(), name.clone().into())).collect();
            Param::new("result", tl!("Match"), ParamKind::choice(options, None))
        } else {
            Param::read_only_text("empty", tl!("Match"), tl!("No matches"))
        };
        let sources = vec![
            ("all".into(), tl!("Effects and Presets").into()),
            ("effects".into(), tl!("Effects Only").into()),
            ("saved".into(), tl!("Saved Presets").into()),
            ("builtIn".into(), tl!("Built-in Presets").into()),
        ];
        let rows = vec![
            Param::new("query", tl!("Search"), ParamKind::text("")),
            choice,
            Param::new("source", tl!("Show"), ParamKind::choice(sources, Some("all".into()))),
            Param::new("preset", tl!("Preset Name"), ParamKind::text("")),
        ];
        ParamDialog::command("quickApply", tl!("Apply Effect or Preset"), rows)
            .ok_label(tl!("Apply").into())
            .ok_enabled(enabled)
            .values(Bind::bound(fields))
            .opens_on_field(true)
            .shaped(command_forms::width(command_forms::MENU_DIALOG))
    });
    command_forms::open(app, ctx, form, Box::new(owner))
}

struct Owner(Arc<Vec<Entry>>);

impl FormOwner for Owner {
    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        let key = result.fields.text("result").unwrap_or_default();
        let entry = key.parse::<usize>().ok().and_then(|i| self.0.get(i));
        let Some(entry) = entry.filter(|_| matches(&self.0, &result.fields).iter().any(|(id, _)| id == key)) else {
            return Accepted::Refused(tl!("Choose a matching effect or preset.").into());
        };
        if app.session.state.selection.is_empty() {
            return Accepted::Refused(tl!("Select a timeline clip first.").into());
        }
        match app.session.execute(entry.command, entry.args.clone()) {
            Ok(_) => {
                let name = &entry.label;
                announce(ctx, tlf!("Applied {name}", name), Politeness::Polite);
                Accepted::Close
            }
            Err(e) => Accepted::Refused(e.to_string()),
        }
    }
}
