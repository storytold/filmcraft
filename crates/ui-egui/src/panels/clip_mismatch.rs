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

/// The edit a prompt holds, and what the prompt showed: the clip, the sequence and both settings.
/// An answer applies only while all of them are still what the prompt showed.
struct Held {
    command: String,
    params: Value,
    item: ItemId,
    sequence: ItemId,
    shown: (String, String),
}

/// The clip, the active sequence and both settings as the prompt describes them, while `item`
/// still mismatches the active sequence.
fn shown(app: &FilmcraftApp, item: ItemId) -> Option<(ItemId, (String, String))> {
    let clip = filmcraft_engine::commands::clip_mismatch(&app.session, item)?;
    let id = app.session.state.active_sequence?;
    let sequence = app.session.active_sequence()?;
    Some((id, (describe(&clip), describe(&sequence.settings))))
}

/// Ask about a mismatch, returning whether the edit was held.
pub(crate) fn ask(app: &mut FilmcraftApp, ctx: &egui::Context, command: &str, params: &Value) -> bool {
    if !app.session.prefs.timeline.clip_mismatch_warning || params.get("matchSequence").is_some() {
        return false;
    }
    let Some(item) = clip_of(app, command, params) else { return false };
    let Some((sequence, (clip, settings))) = shown(app, item) else { return false };
    let key = egui::Id::unique("filmcraft.clipMismatch");
    let mut ids = ctx.data(|data| data.get_temp::<Vec<egui::Id>>(key)).unwrap_or_default();
    let instance = egui::Id::unique(("filmcraft.clipMismatch", ctx.cumulative_pass_nr(), ids.len()));
    let prompt = StandardPrompt::custom(tl!("This clip does not match the sequence settings."))
        .title(tl!("Clip Mismatch Warning"))
        // The clip's and the sequence's settings are one paragraph of two lines, as production's.
        .paragraph(format!("{}\n{}", tlf!("Clip: {settings}", settings = clip), tlf!("Sequence: {settings}", settings = settings)))
        .paragraph(tl!("Change the sequence to match the clip's settings?"))
        .paragraph(tl!("If you skip this warning, future edits keep the sequence settings."))
        .dont_show_again()
        .button(PromptChoice::Proceed, tl!("Change Sequence Settings"))
        .button(PromptChoice::Alternate, tl!("Keep Existing Settings"))
        .automation_key("clipMismatch")
        // Production's message box stood 502 points across, less its margins.
        .box_width(craft::ui::contract::LeastWidth::Points(446))
        .tag(Held { command: command.to_owned(), params: params.clone(), item, sequence, shown: (clip, settings) })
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

/// A queued drop must not change an empty timeline while a held edit
/// is relying on it remaining empty.
pub(crate) fn pending(ctx: &egui::Context) -> bool {
    let key = egui::Id::unique("filmcraft.clipMismatch");
    ctx.data(|data| data.get_temp::<Vec<egui::Id>>(key).is_some_and(|ids| !ids.is_empty()))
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
    let Some(Held { command, mut params, item, sequence, shown: settings }) = answer.take_tag::<Held>() else { return };
    // The clip, the sequence or their settings changed while the question was open: the answer
    // was given about something else, so the edit is not made.
    let now = clip_of(app, &command, &params).filter(|now| *now == item).and_then(|item| shown(app, item));
    if now != Some((sequence, settings)) {
        app.ui.status = tl!("The clip or the sequence changed while the Clip Mismatch question was open; the edit was not made.").into();
        return;
    }
    if let Some(object) = params.as_object_mut() {
        object.insert("matchSequence".into(), json!(change));
    }
    if let Err(error) = app.session.execute(&command, params) {
        app.ui.status = error.to_string();
        return;
    }
    // A cancelled, stale or refused edit must leave the preference alone.
    if answer.skip
        && let Err(error) = app.session.execute("prefs.set", json!({"key": "timeline.clipMismatchWarning", "value": false}))
    {
        app.ui.status = error.to_string();
    }
}
