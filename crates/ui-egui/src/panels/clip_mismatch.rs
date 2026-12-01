//! Ask before placing a clip whose settings differ from an empty sequence.

use craft::ui::dialog::{DialogResult, PromptChoice, StandardPrompt};
use filmcraft_engine::project::{ItemId, SequenceSettings};
use serde_json::{Value, json};

use crate::FilmcraftApp;

fn clip_of(app: &FilmcraftApp, command: &str, params: &Value) -> Option<ItemId> {
    match command {
        "timeline.place" => params.get("item").and_then(Value::as_u64).or_else(|| params.get("items")?.as_array()?.first()?.as_u64()).map(ItemId),
        "source.insert" | "source.overwrite" => app.session.state.source_item,
        _ => None,
    }
}

fn describe(st: &SequenceSettings) -> String {
    let (n, d) = st.par;
    let par = if n == d { String::new() } else { format!(" ({:.4})", f64::from(n) / f64::from(d.max(1))) };
    format!("{} x {}{par} · {} fps", st.width, st.height, st.frame_rate.label())
}

/// Ask about a mismatch, returning whether the edit was held.
pub(crate) fn ask(app: &mut FilmcraftApp, ctx: &egui::Context, command: &str, params: &Value) -> bool {
    if !app.session.prefs.timeline.clip_mismatch_warning || params.get("matchSequence").is_some() {
        return false;
    }
    let Some(item) = clip_of(app, command, params) else { return false };
    let Some(clip) = filmcraft_engine::commands::clip_mismatch(&app.session, item) else { return false };
    let Some(seq) = app.session.active_sequence() else { return false };
    let key = egui::Id::unique("filmcraft.clipMismatch");
    let mut ids = ctx.data(|data| data.get_temp::<Vec<egui::Id>>(key)).unwrap_or_default();
    let instance = egui::Id::unique(("filmcraft.clipMismatch", ctx.cumulative_pass_nr(), ids.len()));
    let prompt = StandardPrompt::custom(tl!("This clip does not match the sequence settings."))
        .title(tl!("Clip Mismatch Warning"))
        // The clip's and the sequence's settings are one paragraph of two lines, as production's.
        .paragraph(format!(
            "{}\n{}",
            tlf!("Clip: {settings}", settings = describe(&clip)),
            tlf!("Sequence: {settings}", settings = describe(&seq.settings))
        ))
        .paragraph(tl!("Change the sequence to match the clip's settings?"))
        .button(PromptChoice::Proceed, tl!("Change Sequence Settings"))
        .button(PromptChoice::Alternate, tl!("Keep Existing Settings"))
        .automation_key("clipMismatch")
        .tag((command.to_owned(), params.clone()))
        .instance(instance);
    let id = super::dialogs::host(ctx).with(|host| host.open(prompt));
    ids.push(id);
    ctx.data_mut(|data| data.insert_temp(key, ids));
    true
}

/// Run an edit, holding it for the mismatch question when necessary.
pub(crate) fn execute(app: &mut FilmcraftApp, ctx: &egui::Context, command: &str, params: Value) -> Result<Value, String> {
    if ask(app, ctx, command, &params) {
        return Ok(json!({"dialog": "clipMismatch"}));
    }
    app.session.execute(command, params).map_err(|e| e.to_string())
}

/// Take the question's answer and recheck that the edit still has a mismatch.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let key = egui::Id::unique("filmcraft.clipMismatch");
    let mut ids = ctx.data(|data| data.get_temp::<Vec<egui::Id>>(key)).unwrap_or_default();
    let mut results = Vec::new();
    ids.retain(|id| {
        if let Some(result) = super::dialogs::host(ctx).with(|host| host.take_by_id::<StandardPrompt>(*id)) {
            results.push(result);
            false
        } else {
            true
        }
    });
    ctx.data_mut(|data| data.insert_temp(key, ids));
    for result in results {
        apply(app, result);
    }
}

fn apply(app: &mut FilmcraftApp, result: DialogResult<craft::ui::dialog::PromptAnswer>) {
    let DialogResult::Ok(mut answer) = result else { return };
    let change = match answer.choice {
        PromptChoice::Proceed => true,
        PromptChoice::Alternate => false,
        _ => return,
    };
    let Some((command, mut params)) = answer.take_tag::<(String, Value)>() else { return };
    if clip_of(app, &command, &params).and_then(|item| filmcraft_engine::commands::clip_mismatch(&app.session, item)).is_none() {
        return;
    }
    if let Some(object) = params.as_object_mut() {
        object.insert("matchSequence".into(), json!(change));
    }
    if let Err(error) = app.session.execute(&command, params) {
        app.ui.status = error.to_string();
    }
}
