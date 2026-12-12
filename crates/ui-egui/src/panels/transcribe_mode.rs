//! Choose how to transcribe a long recording before starting it.

use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{DialogFields, FieldValue, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use serde_json::{Value, json};

use super::command_forms::{self, Accepted, FormOwner};
use crate::FilmcraftApp;

const KEY: &str = "transcribeMode";

/// Ask for a mode when the engine's current plan says the recording is long enough to offer a choice.
pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value, menu: bool) -> Option<Result<Value, String>> {
    if !menu || id != "transcript.generate" || params.get("mode").is_some() {
        return None;
    }
    match open_if_needed(app, ctx, id, params.clone()) {
        Ok(true) => Some(Ok(json!({"dialog": KEY}))),
        Ok(false) => None,
        Err(e) => Some(Err(e)),
    }
}

/// Called after a command form has collected its parameters, so the plan uses the chosen track and language.
pub(crate) fn open_if_needed(app: &mut FilmcraftApp, ctx: &egui::Context, command: &str, params: Value) -> Result<bool, String> {
    let mut plan_params = params.clone();
    if command == "sequence.transcribe" {
        let sequence = app.session.active_sequence().ok_or_else(|| "no active sequence".to_owned())?;
        let selected_track = params["track"].as_str().unwrap_or("mix");
        let items: Vec<u64> = sequence
            .audio_tracks
            .iter()
            .enumerate()
            .filter(|(i, _)| selected_track.eq_ignore_ascii_case("mix") || selected_track.eq_ignore_ascii_case(&format!("A{}", i + 1)))
            .flat_map(|(_, track)| track.items.iter().filter(|clip| clip.enabled).map(|clip| clip.item.0))
            .fold(Vec::new(), |mut items, item| {
                if !items.contains(&item) {
                    items.push(item);
                }
                items
            });
        plan_params["items"] = json!(items);
    }
    let plan = app.session.execute("transcript.plan", plan_params).map_err(|e| e.to_string())?;
    if !plan["askUser"].as_bool().unwrap_or(false) {
        return Ok(false);
    }
    let recommended = plan["recommended"].as_str().filter(|m| matches!(*m, "whole" | "segmented")).unwrap_or("segmented");
    let last = app.ui.extras.last_transcribe_mode.as_deref().filter(|m| matches!(*m, "whole" | "segmented"));
    let mode = last.unwrap_or(recommended);
    let part_seconds = params["partSeconds"].as_u64().unwrap_or(0);
    let fields = DialogFields::from_pairs([("mode", FieldValue::Text(mode.to_owned())), ("partSeconds", FieldValue::Text(part_seconds.to_string()))]);
    let plan_for_rows = plan.clone();
    let form = HostedParamDialog::command(ctx, KEY, fields, move |fields| {
        let options =
            vec![("whole".to_owned(), tl!("Transcribe all at once").into()), ("segmented".to_owned(), tl!("Transcribe in segments and resume").into())];
        let sizes = vec![("0".to_owned(), tl!("Automatic (largest that fits)").into()), ("600".to_owned(), tl!("10 minutes").into())];
        let rows = vec![
            Param::content_line("summary", reason(&plan_for_rows)),
            Param::new("mode", tl!("Transcription mode"), ParamKind::radio(options, None)),
            Param::new("partSeconds", tl!("Segment size"), ParamKind::radio(sizes, None)).visible_when("mode", "segmented"),
            Param::content_line("details", format!("{}; {}", memory(&plan_for_rows), parts(&plan_for_rows))),
        ];
        ParamDialog::command(KEY, tl!("Long Recording"), rows)
            .ok_label(tl!("Transcribe").into())
            .cancel_label(tl!("Cancel").into())
            .shaped(command_forms::width(command_forms::MENU_DIALOG))
            .values(Bind::bound(fields))
    });
    command_forms::open(app, ctx, form, Box::new(ModeForm { command: command.to_owned(), params, plan }))?;
    Ok(true)
}

struct ModeForm {
    command: String,
    params: Value,
    plan: Value,
}

impl FormOwner for ModeForm {
    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        let fields = &result.fields;
        let mode = fields
            .text("mode")
            .filter(|m| matches!(*m, "whole" | "segmented"))
            .unwrap_or_else(|| self.plan["recommended"].as_str().filter(|m| matches!(*m, "whole" | "segmented")).unwrap_or("segmented"));
        let mut params = self.params.clone();
        params["mode"] = json!(mode);
        if mode == "segmented" {
            params["partSeconds"] = json!(fields.text("partSeconds").and_then(|s| s.parse::<u64>().ok()).filter(|s| matches!(*s, 0 | 600)).unwrap_or(0));
        }
        // Transcript Generate already checks the model in menus::invoke; Sequence Transcribe normally checks it in its first form.
        let start = if self.command == "sequence.transcribe" && super::speech_model::request(app, &self.command, params.clone()) {
            Ok(())
        } else {
            crate::menus::invoke(app, ctx, &self.command, params).map(|_| ())
        };
        match start {
            Ok(()) => {
                app.ui.extras.last_transcribe_mode = Some(mode.to_owned());
                result.remember(ctx);
                Accepted::Close
            }
            Err(e) => Accepted::Refused(e),
        }
    }
}

fn reason(plan: &Value) -> String {
    let duration = plan["durationSeconds"].as_f64().unwrap_or_default();
    let minutes = (duration / 60.0).round() as u64;
    let reason = match plan["reasonCode"].as_str().unwrap_or("long") {
        "resume" => tl!("A previous run can continue from its saved segments."),
        "memory" => tl!("The estimated memory is high compared with available memory."),
        "fits" => tl!("The recording is under an hour and the estimate fits available memory."),
        _ => tl!("Choose how to process this long recording."),
    };
    tlf!("Long recording ({minutes} minutes). {reason}", minutes, reason)
}

fn memory(plan: &Value) -> String {
    let format = |v: &Value| v.as_u64().map(|n| format!("{:.1} GB", n as f64 / 1_000_000_000.0)).unwrap_or_else(|| tl!("unknown").into());
    tlf!("Estimated memory: {need}; available: {available}", need = format(&plan["needBytes"]), available = format(&plan["availableBytes"]))
}

fn parts(plan: &Value) -> String {
    let count = plan["parts"].as_u64().unwrap_or(1);
    let seconds = plan["partSeconds"].as_u64().unwrap_or(600);
    tlf!("Recommended size: {minutes} minutes, about {count} segment(s)", minutes = seconds.div_ceil(60), count)
}
