//! Conflict prompt for a linked EffectCraft `.ecproj` whose file changed on disk and could not be
//! reloaded automatically. Reload keeps the external file; Keep FilmCraft Version writes the local
//! composition back; Decide Later leaves the conflict for the link banner's Reload/Keep controls.

use craft::ui::contract::LeastWidth;
use craft::ui::dialog::{DialogId, DialogResult, PromptChoice, StandardPrompt};
use filmcraft_engine::compositing::LinkedConflict;
use filmcraft_project::FileStamp;
use serde_json::json;

use crate::FilmcraftApp;

/// The conflict a prompt was opened for: an answer applies only while the same item and stamps are
/// still shown.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ConflictTag {
    item: u64,
    path: String,
    recorded: Option<FileStamp>,
    found: Option<FileStamp>,
}

impl ConflictTag {
    fn of(conflict: &LinkedConflict) -> Self {
        Self { item: conflict.item.0, path: conflict.path.clone(), recorded: conflict.recorded, found: conflict.found }
    }

    fn matches(&self, conflict: &LinkedConflict) -> bool {
        self.item == conflict.item.0 && self.path == conflict.path && self.recorded == conflict.recorded && self.found == conflict.found
    }
}

#[derive(Clone)]
struct OpenPrompt {
    id: DialogId,
    tag: ConflictTag,
}

/// Conflicts the user chose to decide later, not asked again until the external file changes again.
#[derive(Clone, Default)]
struct Dismissed(Vec<ConflictTag>);

fn open_key() -> egui::Id {
    egui::Id::unique("filmcraft.linkedConflict.open")
}

fn dismissed_key() -> egui::Id {
    egui::Id::unique("filmcraft.linkedConflict.dismissed")
}

/// Opens the conflict prompt for the first linked composition whose file changed on disk and was
/// not reloaded, unless the same conflict was dismissed or another prompt is already open.
pub(crate) fn check(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let open: Vec<OpenPrompt> = ctx.data(|data| data.get_temp(open_key())).unwrap_or_default();
    if !open.is_empty() {
        return;
    }
    let dismissed: Dismissed = ctx.data(|data| data.get_temp(dismissed_key())).unwrap_or_default();
    let Some(conflict) =
        filmcraft_engine::compositing::linked_conflicts(&app.session).into_iter().find(|conflict| !dismissed.0.iter().any(|tag| tag.matches(conflict)))
    else {
        return;
    };
    let name = std::path::Path::new(&conflict.path).file_name().and_then(|n| n.to_str()).unwrap_or(&conflict.path).to_string();
    let tag = ConflictTag::of(&conflict);
    let prompt = StandardPrompt::custom(tlf!("The linked EffectCraft project “{name}” changed on disk and could not be reloaded automatically.", name = name))
        .title(tl!("EffectCraft Project Changed on Disk"))
        .paragraph(tlf!("File: {path}", path = conflict.path))
        .paragraph(tl!("Reload from File keeps the external EffectCraft version. Keep FilmCraft Version writes this composition back to the file."))
        .button(PromptChoice::Proceed, tl!("Reload from File"))
        .button(PromptChoice::Alternate, tl!("Keep FilmCraft Version"))
        .button(PromptChoice::Cancel, tl!("Decide Later"))
        .automation_key("linkedEffectCraftConflict")
        .instance(("linkedEffectCraftConflict", conflict.item.0, ctx.cumulative_pass_nr()))
        .box_width(LeastWidth::Points(420))
        .tag(tag.clone());
    let id = super::dialogs::host(ctx).with(|host| host.open(prompt));
    ctx.data_mut(|data| data.insert_temp(open_key(), vec![OpenPrompt { id, tag }]));
}

/// Takes the prompt's answer and resolves the conflict through the engine command.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let mut open: Vec<OpenPrompt> = ctx.data_mut(|data| data.remove_temp(open_key())).unwrap_or_default();
    if open.is_empty() {
        return;
    }
    let mut dismissed: Dismissed = ctx.data_mut(|data| data.remove_temp(dismissed_key())).unwrap_or_default();
    let mut keep = Vec::new();
    for entry in open.drain(..) {
        let answer = super::dialogs::host(ctx).with(|host| host.take_by_id::<StandardPrompt>(entry.id));
        let Some(result) = answer else {
            keep.push(entry);
            continue;
        };
        let mut record_dismissed = true;
        if let DialogResult::Ok(answer) = result {
            let action = match answer.choice {
                PromptChoice::Proceed => Some("reload"),
                PromptChoice::Alternate => Some("keepLocal"),
                _ => None,
            };
            if let Some(action) = action {
                record_dismissed = false;
                if let Err(error) = app.session.execute("composition.resolveConflict", json!({"item": entry.tag.item, "action": action})) {
                    app.ui.status = error.to_string();
                    record_dismissed = true;
                }
            }
        }
        if record_dismissed {
            dismissed.0.push(entry.tag.clone());
        }
    }
    ctx.data_mut(|data| data.insert_temp(open_key(), keep));
    ctx.data_mut(|data| data.insert_temp(dismissed_key(), dismissed));
}
